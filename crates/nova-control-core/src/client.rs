use nova_link::{Backoff, Dialer, Event};
use nova_pair::{App, PairingClient};
use nova_proto::{
    Capabilities, ControlAttentionList, ControlAttentionResolve, Envelope, ErrorCode, Hello,
    Message, PROTOCOL_MINOR, PROTOCOL_VERSION,
};
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

const VOICE_MINOR: u64 = 9;
use crate::VOICE_SAMPLE_RATE as SAMPLE_RATE;
const FRAME_SAMPLES: usize = SAMPLE_RATE as usize / 50;
const MAX_VOICE_REFS: usize = 16;

pub use nova_proto::{
    ControlAttentionChanged as AttentionChanged, ControlAttentionListResult as AttentionList,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnState {
    Connected,
    Connecting,
    Offline { reason: String },
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum ClientError {
    #[error("offline")]
    Offline,
    #[error("Actualiza core para usar los secretos")]
    SecretsUnsupported,
    #[error("request timed out")]
    Timeout,
    #[error("core error {code:?}: {message}")]
    Core { code: String, message: String },
    #[error("protocol: {0}")]
    Protocol(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SecretSnapshot {
    pub supported: bool,
    pub secrets: Vec<nova_proto::SecretEntry>,
}

enum Reply {
    Single(oneshot::Sender<Result<Message, ClientError>>),
    Chat(mpsc::UnboundedSender<ChatReply>),
}
impl Reply {
    fn is_closed(&self) -> bool {
        match self {
            Self::Single(tx) => tx.is_closed(),
            Self::Chat(tx) => tx.is_closed(),
        }
    }
    fn fail(self, error: ClientError) {
        match self {
            Self::Single(tx) => {
                let _ = tx.send(Err(error));
            }
            Self::Chat(tx) => {
                let (code, message) = error_parts(error);
                let _ = tx.send(ChatReply { turn_id: None, event: ChatEvent::Error { code, message } });
            }
        }
    }
}
fn error_parts(error: ClientError) -> (String, String) {
    match error {
        ClientError::Offline => ("offline".into(), "connection lost".into()),
        ClientError::SecretsUnsupported => ("unsupported".into(), "Actualiza core para usar los secretos".into()),
        ClientError::Timeout => ("timeout".into(), "request timed out".into()),
        ClientError::Core { code, message } => (code, message),
        ClientError::Protocol(message) => ("protocol".into(), message),
        ClientError::InvalidInput(message) => ("invalid".into(), message),
    }
}
fn wire_code(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::NotFound => "not_found",
        ErrorCode::NoScreen => "no_screen",
        ErrorCode::Denied => "denied",
        ErrorCode::Timeout => "timeout",
        ErrorCode::Offline => "offline",
        ErrorCode::Unavailable => "unavailable",
        ErrorCode::Invalid => "invalid",
        ErrorCode::AlreadyBound => "already_bound",
        ErrorCode::Internal => "internal",
        ErrorCode::Unsupported => "unsupported",
        ErrorCode::Busy => "busy",
        ErrorCode::RateLimited => "rate_limited",
        ErrorCode::Limit => "limit",
        ErrorCode::Unauthorized => "unauthorized",
        ErrorCode::Unknown => "unknown",
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatEvent {
    Tool { name: String },
    Delta { text: String },
    Final { text: String, aborted: bool },
    Error { code: String, message: String },
}
/// A reply event and the optional shared turn identifier supplied by core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatReply {
    pub turn_id: Option<u64>,
    pub event: ChatEvent,
}

/// One event in an unsolicited Nova chat stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatPush {
    pub chat_id: String,
    pub event: ChatEvent,
    pub origin: String,
    pub asks: Option<Vec<nova_proto::PushAsk>>,
}

fn route_chat_push(message: &Message, tx: &broadcast::Sender<ChatPush>) -> bool {
    let Message::ControlChatPush(push) = message else {
        return false;
    };
    use nova_proto::ControlChatPushKind::*;
    let event = match push.kind {
        Delta => ChatEvent::Delta {
            text: push.text.clone().unwrap_or_default(),
        },
        Final => ChatEvent::Final {
            text: push.text.clone().unwrap_or_default(),
            aborted: push.aborted.unwrap_or(false),
        },
        Error => ChatEvent::Error {
            code: push.code.clone().unwrap_or_else(|| "protocol".into()),
            message: push.message.clone().unwrap_or_default(),
        },
    };
    let origin = match push.origin {
        nova_proto::ControlChatOrigin::Nova => "nova",
    };
    let _ = tx.send(ChatPush {
        chat_id: push.chat_id.clone(),
        event,
        origin: origin.into(),
        asks: push.asks.clone(),
    });
    true
}

fn route_turn_event(envelope: &Envelope, pending: &mut HashMap<String, Reply>, turns: &broadcast::Sender<nova_proto::ControlTurnEvent>) {
    if let Message::ControlTurnEvent(event) = &envelope.message {
        if event.kind == nova_proto::ControlTurnEventKind::User {
            if let Some(Reply::Chat(tx)) = envelope.r#ref.as_ref().and_then(|id| pending.get(id)) {
                let _ = tx.send(ChatReply { turn_id: Some(event.turn_id), event: ChatEvent::Delta { text: String::new() } });
            }
        }
        let _ = turns.send(event.clone());
    }
}

fn route_quiet(
    envelope: &Envelope,
    tx: &broadcast::Sender<nova_proto::ControlQuietChanged>,
) -> bool {
    if let Message::ControlQuietChanged(change) = &envelope.message {
        if envelope.r#ref.is_none() && envelope.refusal().is_none() {
            let _ = tx.send(change.clone());
        }
        return true;
    }
    false
}

fn quiet_unsupported(message: &Message, minor: u64) -> bool {
    minor < nova_proto::QUIET_MINOR
        && matches!(
            message,
            Message::ControlQuietGet(_)
                | Message::ControlQuietSetManual(_)
                | Message::ControlQuietScheduleSave(_)
                | Message::ControlQuietScheduleRemove(_)
        )
}

fn route_style(envelope: &Envelope, tx: &broadcast::Sender<nova_proto::ControlStyleChanged>) -> bool {
    if let Message::ControlStyleChanged(change) = &envelope.message {
        if envelope.r#ref.is_none() && envelope.refusal().is_none() { let _ = tx.send(change.clone()); }
        return true;
    }
    false
}

fn location_unsupported(message: &Message, minor: u64) -> bool {
    minor < nova_proto::LOCATION_MINOR && matches!(message, Message::ControlLocationGet(_) | Message::ControlLocationSet(_))
}

fn route_voice_devices(envelope: &Envelope, tx: &broadcast::Sender<nova_proto::ControlVoiceDevicesResult>) -> bool {
    if envelope.r#ref.is_none() {
        if let Message::ControlVoiceDevicesResult(result) = &envelope.message {
            if envelope.refusal().is_none() { let _ = tx.send(result.clone()); }
            return true;
        }
    }
    false
}

fn route_time_zone(envelope: &Envelope, tx: &broadcast::Sender<nova_proto::ControlTimeZoneChanged>) -> bool {
    if let Message::ControlTimeZoneChanged(change) = &envelope.message {
        if envelope.r#ref.is_none() && envelope.refusal().is_none() { let _ = tx.send(change.clone()); }
        true
    } else { false }
}

fn route_location(envelope: &Envelope, tx: &broadcast::Sender<nova_proto::ControlLocationChanged>) -> bool {
    if let Message::ControlLocationChanged(change) = &envelope.message {
        if envelope.r#ref.is_none() && envelope.refusal().is_none() { let _ = tx.send(change.clone()); }
        true
    } else { false }
}

fn route_settings(envelope: &Envelope, tx: &broadcast::Sender<nova_proto::ControlSettingsChanged>) -> bool {
    if let Message::ControlSettingsChanged(change) = &envelope.message {
        if envelope.r#ref.is_none() && envelope.refusal().is_none() { let _ = tx.send(change.clone()); }
        true
    } else { false }
}

fn route_brain_model(envelope: &Envelope, tx: &broadcast::Sender<nova_proto::ControlBrainModel>) -> bool {
    if let Message::ControlBrainModelChanged(change) = &envelope.message {
        if envelope.r#ref.is_none() && envelope.refusal().is_none() { let _ = tx.send(change.clone()); }
        true
    } else { false }
}

fn route_desktop(env: &Envelope, tx: &watch::Sender<nova_proto::ControlDesktopChanged>, now_ms: u64) -> bool {
    match &env.message {
        Message::ControlDesktopRequest(request) => {
            if env.r#ref.is_none() && env.refusal().is_none() {
                tx.send_if_modified(|snapshot| {
                    if snapshot.pending.iter().any(|item| item.request_id == request.request_id) { return false; }
                    snapshot.pending.push(nova_proto::ControlDesktopPending { request_id: request.request_id, node: request.node.clone(), controller: request.controller.clone(), expires_ms: now_ms.saturating_add(120_000) });
                    true
                });
            }
            true
        }
        Message::ControlDesktopChanged(snapshot) => {
            if env.refusal().is_none() { tx.send_if_modified(|current| { if *current == *snapshot { false } else { *current = snapshot.clone(); true } }); }
            env.r#ref.is_none()
        }
        _ => false,
    }
}

fn presence_message(minor: u64, active: bool) -> Option<Message> {
    (minor >= 7).then_some(Message::ControlPresence(nova_proto::ControlPresence {
        active,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
    Value(String),
    Cancel,
}
/// Fire-and-forget voice command that can be rejected asynchronously.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceCommandKind { SetVoice, ListenCancel, SpeakCancel, SpeakDone }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceEvent {
    ListenEnded { stream_id: u32, reason: String },
    Transcript { stream_id: u32, text: String },
    SpeakStart { turn_id: u64, stream_id: u32, sample_rate: u32, text: String },
    SpeakAudio { stream_id: u32, seq: u32, pcm: Vec<i16>, last: bool },
    SpeakEnd { stream_id: u32, reason: Option<String> },
    VoiceRejected { command: VoiceCommandKind, stream_id: Option<u32>, code: String, message: String },
}

fn voice_command_identity(message: &Message) -> Result<(VoiceCommandKind, Option<u32>), ClientError> {
    match message {
        Message::ControlVoiceSet(_) => Ok((VoiceCommandKind::SetVoice, None)),
        Message::ControlListenCancel(m) => Ok((VoiceCommandKind::ListenCancel, Some(m.stream_id))),
        Message::ControlSpeakCancel(m) => Ok((VoiceCommandKind::SpeakCancel, Some(m.stream_id))),
        Message::ControlSpeakDone(m) => Ok((VoiceCommandKind::SpeakDone, Some(m.stream_id))),
        _ => Err(ClientError::Protocol("invalid fire-and-forget voice command".into())),
    }
}

fn prepare_voice_message(message: &Message, ack: oneshot::Sender<Result<(), ClientError>>) -> Option<(VoiceCommandKind, Option<u32>, oneshot::Sender<Result<(), ClientError>>)> {
    match voice_command_identity(message) {
        Ok((command, stream_id)) => Some((command, stream_id, ack)),
        Err(error) => { let _ = ack.send(Err(error)); None }
    }
}

struct VoiceCmd {
    epoch: u64,
    kind: VoiceCmdKind,
    ack: oneshot::Sender<Result<(), ClientError>>,
}
enum VoiceCmdKind {
    Msg(Message),
    Frames(Vec<nova_proto::Frame>),
}
impl VoiceCmd {
    fn fail(self, error: ClientError) { let _ = self.ack.send(Err(error)); }
}

fn voice_unsupported() -> ClientError {
    ClientError::Core { code: "unsupported".into(), message: "voice requires protocol minor 9".into() }
}

fn gate_voice_command(cmd: VoiceCmd, epoch: u64, minor: u64) -> Option<VoiceCmd> {
    if cmd.ack.is_closed() { return None; }
    let error = if cmd.epoch != epoch { Some(ClientError::Offline) }
        else if minor < VOICE_MINOR { Some(voice_unsupported()) }
        else { None };
    if let Some(error) = error { cmd.fail(error); None } else { Some(cmd) }
}

/// Returns true for handled voice messages, including discarded partial transcripts.
fn route_voice(env: &Envelope, tx: &broadcast::Sender<VoiceEvent>, speak: &mut Option<u32>, refs: &mut VecDeque<(String, VoiceCommandKind, Option<u32>)>) -> bool {
    if let Message::Error(error) = &env.message {
        if let Some(position) = env.r#ref.as_ref().and_then(|id| refs.iter().position(|(tracked, _, _)| tracked == id)) {
            let (_, command, stream_id) = refs.remove(position).unwrap();
            let _ = tx.send(VoiceEvent::VoiceRejected { command, stream_id, code: wire_code(error.code).into(), message: error.message.clone() });
            return true;
        }
    }
    let event = match &env.message {
        Message::ControlListenEnd(end) => {
            use nova_proto::ControlListenEndReason::*;
            let reason = match end.reason { Limit => "limit", Cancelled => "cancelled", Error => "error", Unknown => "unknown" };
            VoiceEvent::ListenEnded { stream_id: end.stream_id, reason: reason.into() }
        },
        Message::ControlTranscript(t) if t.final_ => VoiceEvent::Transcript { stream_id: t.stream_id, text: t.text.clone() },
        Message::ControlTranscript(_) => return true,
        Message::ControlSpeakStart(s) => { *speak = Some(s.stream_id); VoiceEvent::SpeakStart { turn_id: s.turn_id, stream_id: s.stream_id, sample_rate: s.sample_rate, text: s.text.clone() } },
        Message::ControlSpeakEnd(s) => { if *speak == Some(s.stream_id) { *speak = None; } VoiceEvent::SpeakEnd { stream_id: s.stream_id, reason: s.reason.clone() } },
        _ => return false,
    };
    let _ = tx.send(event);
    true
}
/// Drops non-audio, inactive-stream and odd-length PCM frames.
fn route_voice_frame(f: &nova_proto::Frame, tx: &broadcast::Sender<VoiceEvent>, speak: Option<u32>) {
    if f.kind == nova_proto::FrameKind::Audio && speak == Some(f.stream_id) && f.payload.len() % 2 == 0 {
        let pcm = f.payload.chunks_exact(2).map(|p| i16::from_le_bytes([p[0], p[1]])).collect();
        let _ = tx.send(VoiceEvent::SpeakAudio { stream_id: f.stream_id, seq: f.seq, pcm, last: f.last });
    }
}

struct Request {
    epoch: Option<u64>,
    id: Option<String>,
    message: Message,
    reply: Reply,
}

/// Device facts reported by a control client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub os: String,
    pub user: String,
}

/// Options for connecting a control client.
#[derive(Debug, Clone, Default)]
pub struct ClientConfig {
    pub alternative: Option<String>,
    /// When absent, incoming file offers are rejected.
    pub files_dir: Option<std::path::PathBuf>,
    /// Override process device facts for this connection.
    pub device: Option<DeviceInfo>,
}

impl ClientConfig {
    fn device_info(&self) -> DeviceInfo {
        self.device.clone().unwrap_or_else(|| {
            let info = crate::info("");
            DeviceInfo { os: info.os, user: info.user }
        })
    }
}

/// An outgoing transfer and the metadata supplied at upload time.
#[derive(Debug, Clone, PartialEq)]
pub struct OutgoingFile {
    pub status: nova_proto::FileStatus,
    pub name: Option<String>,
    pub to: Option<nova_proto::FileParty>,
}

impl OutgoingFile {
    pub fn as_json(&self) -> nova_proto::Value {
        let mut value = serde_json::to_value(&self.status).expect("file status serializes");
        value["name"] = serde_json::json!(self.name);
        value["to"] = serde_json::json!(self.to);
        value
    }
}

const OUTGOING_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

struct OutgoingState {
    tx: watch::Sender<Vec<OutgoingFile>>,
    terminal_since: std::sync::Mutex<HashMap<String, tokio::time::Instant>>,
}

impl OutgoingState {
    fn new() -> Arc<Self> {
        Arc::new(Self { tx: watch::channel(Vec::new()).0, terminal_since: std::sync::Mutex::new(HashMap::new()) })
    }

    fn update(&self, change: impl FnOnce(&mut Vec<OutgoingFile>) -> bool) {
        let mut times = self.terminal_since.lock().unwrap_or_else(|error| error.into_inner());
        let now = tokio::time::Instant::now();
        self.tx.send_if_modified(|items| {
            let before = items.len();
            items.retain(|item| !times.get(&item.status.transfer_id).is_some_and(|time| now.duration_since(*time) > OUTGOING_RETENTION));
            let mut changed = before != items.len();
            changed |= change(items);
            times.retain(|id, _| items.iter().any(|item| &item.status.transfer_id == id && terminal_file_state(&item.status.state)));
            for item in items.iter().filter(|item| terminal_file_state(&item.status.state)) {
                times.entry(item.status.transfer_id.clone()).or_insert(now);
            }
            changed
        });
    }

    fn prune(&self) { self.update(|_| false); }
}

fn terminal_file_state(state: &str) -> bool {
    matches!(state, "delivered" | "failed" | "cancelled" | "expired")
}

struct OutgoingGuard { outgoing: Arc<OutgoingState>, id: String, armed: bool }
impl Drop for OutgoingGuard {
    fn drop(&mut self) {
        if self.armed {
            self.outgoing.update(|items| {
                let Some(item) = items.iter_mut().find(|item| item.status.transfer_id == self.id && item.status.state == "sending") else { return false; };
                item.status.state = "failed".into();
                item.status.error = Some("Envío interrumpido".into());
                true
            });
        }
    }
}

fn answer_for_minor(id: i64, value: String, values: Option<Vec<String>>,
    following: Vec<nova_proto::QuestionAnswer>, minor: u64)
    -> Result<nova_proto::ControlAttentionAnswer, ClientError> {
    if minor >= nova_proto::QUESTION_MINOR {
        return Ok(nova_proto::ControlAttentionAnswer { attention_id: id, value, values, following });
    }
    let value = match (values, following.is_empty()) {
        (None, true) => value,
        (Some(mut values), true) if values.len() == 1 && value.trim().is_empty() => values.remove(0),
        _ => return Err(ClientError::Core { code: "unsupported".into(), message: "Actualiza Nova en el servidor para responder con varias opciones.".into() }),
    };
    Ok(nova_proto::ControlAttentionAnswer { attention_id: id, value, values: None, following: vec![] })
}

#[cfg(test)]
mod answer_minor_tests {
    use super::*;

    #[test]
    fn answers_respect_negotiated_minor() {
        let answer = |value: &str, values: Option<Vec<&str>>, minor| {
            answer_for_minor(7, value.into(), values.map(|v| v.into_iter().map(str::to_owned).collect()), vec![], minor)
        };
        let old = nova_proto::QUESTION_MINOR - 1;
        let single = answer("", Some(vec!["A"]), old).unwrap();
        assert_eq!(single.value, "A");
        assert_eq!(single.values, None);
        assert_eq!(answer("yes", None, old).unwrap().value, "yes");
        assert!(answer("", Some(vec!["A", "B"]), old).unwrap_err().to_string().contains("Actualiza Nova en el servidor para responder con varias opciones."));
        assert!(answer("text", Some(vec!["A"]), old).is_err());
        let modern = answer("text", Some(vec!["A", "B"]), nova_proto::QUESTION_MINOR).unwrap();
        assert_eq!(modern.values, Some(vec!["A".into(), "B".into()]));
        assert_eq!(modern.value, "text");
        let following = vec![nova_proto::QuestionAnswer { values: vec!["B".into()], value: String::new() }];
        assert!(answer_for_minor(7, "A".into(), None, following.clone(), old).is_err());
        let modern = answer_for_minor(7, "A".into(), None, following.clone(), nova_proto::QUESTION_MINOR).unwrap();
        assert_eq!(modern.following, following);
    }
}

/// Owns the request channel to a single background link task.
pub struct ControlClient {
    device_id: String,
    uploads: tokio::sync::Mutex<HashMap<TransferKey, UploadSlot>>,
    requests: mpsc::Sender<Request>,
    cancellations: mpsc::Sender<Cancel>,
    state: watch::Receiver<ConnState>,
    attention: broadcast::Sender<AttentionChanged>,
    desktop: watch::Receiver<nova_proto::ControlDesktopChanged>,
    schedule: watch::Receiver<Vec<nova_proto::ScheduleTask>>,
    email: watch::Receiver<Vec<nova_proto::EmailAccount>>,
    mcp: watch::Receiver<Vec<nova_proto::McpServer>>,
    secrets: watch::Receiver<SecretSnapshot>,
    outgoing: Arc<OutgoingState>,
    received_files: watch::Receiver<Vec<crate::ReceivedFile>>,
    chat_push: broadcast::Sender<ChatPush>,
    turns: broadcast::Sender<nova_proto::ControlTurnEvent>,
    conversation: broadcast::Sender<nova_proto::ControlConversationChanged>,
    settings: broadcast::Sender<nova_proto::ControlSettingsChanged>,
    location: broadcast::Sender<nova_proto::ControlLocationChanged>,
    time_zone: broadcast::Sender<nova_proto::ControlTimeZoneChanged>,
    voice_devices: broadcast::Sender<nova_proto::ControlVoiceDevicesResult>,
    style: broadcast::Sender<nova_proto::ControlStyleChanged>,
    quiet: broadcast::Sender<nova_proto::ControlQuietChanged>,
    brain_model: broadcast::Sender<nova_proto::ControlBrainModel>,
    presence: mpsc::Sender<bool>,
    voice: broadcast::Sender<VoiceEvent>,
    voice_cmds: mpsc::Sender<VoiceCmd>,
    voice_epoch: watch::Receiver<Option<u64>>,
}

impl ControlClient {
    /// Load the paired identity and start dialing in the background.
    pub async fn connect(dir: &Path) -> Result<Self, ClientError> {
        Self::connect_with_alternative(dir, None).await
    }

    /// Load the paired identity with an optional locally configured fallback endpoint.
    pub async fn connect_with_alternative(dir: &Path, alternative: Option<&str>) -> Result<Self, ClientError> {
        Self::connect_with_config(dir, ClientConfig {
            alternative: alternative.map(str::to_owned), ..Default::default()
        }).await
    }

    /// Connect with optional endpoint and incoming-file storage configuration.
    pub async fn connect_with_config(dir: &Path, config: ClientConfig) -> Result<Self, ClientError> {
        Self::connect_with_minor(dir, config, PROTOCOL_MINOR).await
    }

    async fn connect_with_minor(dir: &Path, config: ClientConfig, protocol_minor: u64) -> Result<Self, ClientError> {
        Self::connect_with_clock(dir, config, protocol_minor, None).await
    }

    /// Connect with an injectable trust-selection clock for integration tests.
    #[doc(hidden)]
    pub async fn connect_with_trust_clock(
        dir: &Path, clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Result<Self, ClientError> {
        Self::connect_with_clock(dir, ClientConfig::default(), PROTOCOL_MINOR, Some(clock)).await
    }

    async fn connect_with_clock(
        dir: &Path, config: ClientConfig, protocol_minor: u64,
        clock: Option<Arc<dyn Fn() -> i64 + Send + Sync>>,
    ) -> Result<Self, ClientError> {
        // Do not create an identity as a side effect of connect.
        let crate::Status::Paired { id, .. } = crate::status(dir)
            .map_err(|e| ClientError::Protocol(e.to_string()))? else {
            return Err(ClientError::Offline);
        };
        let identity_dir = dir.to_owned();
        let device = config.device_info();
        let mut info = crate::info(&id);
        info.os = device.os.clone();
        info.user = device.user;
        let identity = tokio::task::spawn_blocking(move || match clock {
            Some(clock) => PairingClient::open_with_trust_clock(
                &identity_dir, App::Control, info, clock,
            ),
            None => PairingClient::open(&identity_dir, App::Control, info),
        }).await.map_err(|e| ClientError::Protocol(e.to_string()))?
            .map_err(|e| ClientError::Protocol(e.to_string()))?;
        let creds = identity
            .bound_credentials()
            .map_err(|e| ClientError::Protocol(e.to_string()))?
            .ok_or(ClientError::Offline)?;
        let dialers = build_dialers(&creds, config.alternative.as_deref())?;
        let device_id = creds.node_id.clone();
        let hello = Hello {
            node_id: creds.node_id.clone(),
            client_version: env!("CARGO_PKG_VERSION").into(),
            protocol_version: PROTOCOL_VERSION,
            protocol_minor,
            os: device.os,
            child_nodes: vec![],
            app: Some("control".into()),
            capabilities: Some(Capabilities {
                text_in: true,
                text_out: true,
                screen: Some(Default::default()),
                audio_in: Some(nova_proto::AudioIn { codecs: vec!["pcm16".into()], sample_rates: vec![SAMPLE_RATE], channels: 1, frame_ms: vec![20] }),
                audio_out: Some(nova_proto::AudioOut { codecs: vec!["pcm16".into()], sample_rates: vec![SAMPLE_RATE], channels: 1 }),
                ..Default::default()
            }),
        };
        let (requests, rx) = mpsc::channel(64);
        let (cancellations, cancel_rx) = mpsc::channel(64);
        let (state_tx, state) = watch::channel(ConnState::Connecting);
        let (attention, _) = broadcast::channel(64);
        let (desktop_tx, desktop) = watch::channel(nova_proto::ControlDesktopChanged { pending: vec![], active: vec![], queue: vec![] });
        let (schedule_tx, schedule) = watch::channel(Vec::new());
        let (email_tx, email) = watch::channel(Vec::new());
        let (mcp_tx, mcp) = watch::channel(Vec::new());
        let (secrets_tx, secrets) = watch::channel(SecretSnapshot::default());
        let outgoing = OutgoingState::new();
        let outgoing_weak = Arc::downgrade(&outgoing);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            interval.tick().await;
            loop {
                interval.tick().await;
                let Some(outgoing) = outgoing_weak.upgrade() else { break };
                outgoing.prune();
            }
        });
        let (received_tx, received_files) = watch::channel(Vec::new());
        let receiver = start_file_receiver(crate::received::Receiver::new(config.files_dir, received_tx));
        let (chat_push, _) = broadcast::channel(64);
        let (turns, _) = broadcast::channel(64);
        let (conversation, _) = broadcast::channel(64);
        let (settings, _) = broadcast::channel(64);
        let (location, _) = broadcast::channel(64);
        let (time_zone, _) = broadcast::channel(64);
        let (voice_devices, _) = broadcast::channel(64);
        let (style, _) = broadcast::channel(64);
        let (quiet, _) = broadcast::channel(64);
        let (brain_model, _) = broadcast::channel(64);
        let (presence, presence_rx) = mpsc::channel(64);
        let (voice, _) = broadcast::channel(256);
        let (voice_cmds, voice_rx) = mpsc::channel(64);
        let (voice_epoch_tx, voice_epoch) = watch::channel(None);
        tokio::spawn(run(
            nova_pair::renewal::Renewer::new(identity, &creds),
            dialers,
            creds.client_cert_chain.clone(),
            creds.core_addrs.clone(),
            creds.ca_cert_der.clone(),
            creds.ca_certs.clone(),
            creds.key.clone(),
            dir.to_path_buf(),
            config.alternative.clone(),
            hello,
            rx,
            cancel_rx,
            state_tx,
            receiver,
            (attention.clone(), desktop_tx, schedule_tx, email_tx, mcp_tx, secrets_tx, outgoing.clone(), chat_push.clone(), turns.clone(), conversation.clone(), settings.clone(), location.clone(), time_zone.clone(), voice_devices.clone(), style.clone(), quiet.clone(), brain_model.clone(), presence_rx, voice.clone(), voice_rx, voice_epoch_tx),
        ));
        Ok(Self {
            device_id,
            uploads: tokio::sync::Mutex::new(HashMap::new()),
            requests,
            cancellations,
            state,
            attention,
            desktop,
            schedule,
            email,
            mcp,
            secrets,
            outgoing,
            received_files,
            chat_push,
            turns,
            conversation,
            settings,
            style,
            quiet,
            brain_model,
            location,
            time_zone,
            voice_devices,
            presence,
            voice,
            voice_cmds,
            voice_epoch,
        })
    }
    /// Submit a chat request and receive events until the terminal reply or deadline.
    pub async fn ask(
        &self,
        text: &str,
        timeout_secs: Option<u64>,
    ) -> std::pin::Pin<Box<dyn futures_util::Stream<Item = ChatEvent> + Send>> {
        use futures_util::StreamExt;
        Box::pin(self.ask_with_turns(text, timeout_secs).await.filter_map(|reply| async move {
            if reply.turn_id.is_some() && reply.event == (ChatEvent::Delta { text: String::new() }) { None } else { Some(reply.event) }
        }))
    }

    /// Like `ask`, retaining the optional turn ID on each reply.
    pub async fn ask_with_turns(
        &self,
        text: &str,
        timeout_secs: Option<u64>,
    ) -> std::pin::Pin<Box<dyn futures_util::Stream<Item = ChatReply> + Send>> {
        self.ask_with_attachments(text, timeout_secs, Vec::new()).await
    }

    /// Like `ask_with_turns`, with uploaded attachment transfer IDs.
    pub async fn ask_with_attachments(
        &self,
        text: &str,
        timeout_secs: Option<u64>,
        attachments: Vec<String>,
    ) -> std::pin::Pin<Box<dyn futures_util::Stream<Item = ChatReply> + Send>> {
        let (tx, rx) = mpsc::unbounded_channel();
        let Some((timeout, deadline)) = timeout_secs
            .unwrap_or(300)
            .checked_add(15)
            .map(Duration::from_secs)
            .and_then(|timeout| tokio::time::Instant::now().checked_add(timeout).map(|deadline| (timeout, deadline)))
        else {
            return Box::pin(futures_util::stream::once(async {
                ChatReply { turn_id: None, event: ChatEvent::Error {
                    code: "invalid".into(),
                    message: "timeout is too large".into(),
                }} 
            }));
        };
        let id = match next_id() {
            Ok(id) => id,
            Err(error) => {
                let (code, message) = error_parts(error);
                return Box::pin(futures_util::stream::once(async move {
                    ChatReply { turn_id: None, event: ChatEvent::Error { code, message } }
                }));
            }
        };
        let guard = ChatGuard {
            id: Some(id.clone()),
            cancellations: self.cancellations.clone(),
        };
        let reply = Reply::Chat(tx);
        if !matches!(*self.state.borrow(), ConnState::Connected) {
            reply.fail(ClientError::Offline);
        } else {
            let request = Request {
                epoch: None,
                id: Some(id),
                message: Message::ControlTextInput(nova_proto::ControlTextInput { attachments,
                    text: text.into(),
                    timeout_secs,
                }),
                reply,
            };
            match tokio::time::timeout_at(deadline, self.requests.reserve()).await {
                Ok(Ok(permit)) => permit.send(request),
                Ok(Err(_)) => request.reply.fail(ClientError::Offline),
                Err(_) => request.reply.fail(ClientError::Timeout),
            }
        }
        Box::pin(futures_util::stream::unfold(
            (rx, false, guard, Some(deadline), None),
            move |(mut rx, done, mut guard, mut receive_deadline, mut turn_id)| async move {
                if done {
                    return None;
                }
                let result = match receive_deadline {
                    Some(deadline) => tokio::time::timeout_at(deadline, rx.recv()).await,
                    None => Ok(rx.recv().await),
                };
                let (event, received) = match result {
                    Ok(Some(event)) => (event, true),
                    Ok(None) => (
                        ChatReply { turn_id: None, event: ChatEvent::Error {
                            code: "offline".into(),
                            message: "connection lost".into(),
                        } },
                        true,
                    ),
                    Err(_) => (
                        ChatReply { turn_id, event: ChatEvent::Error {
                            code: "timeout".into(),
                            message: "request timed out".into(),
                        } },
                        false,
                    ),
                };
                let accepted = turn_id.is_none() && event.turn_id.is_some()
                    && event.event == (ChatEvent::Delta { text: String::new() });
                if event.turn_id.is_some() {
                    turn_id = event.turn_id;
                }
                if received {
                    if accepted {
                        // The acceptance marker precedes queueing, not execution.
                        receive_deadline = None;
                    } else if matches!(event.event, ChatEvent::Delta { .. } | ChatEvent::Tool { .. }) {
                        receive_deadline = tokio::time::Instant::now().checked_add(timeout);
                    }
                }
                let done = matches!(event.event, ChatEvent::Final { .. } | ChatEvent::Error { .. });
                if done && received {
                    guard.id = None;
                }
                Some((event, (rx, done, guard, receive_deadline, turn_id)))
            },
        ))
    }
    /// Fetch brain model choices.
    pub async fn brain_options_get(&self) -> Result<nova_proto::ControlBrainOptionsResult, ClientError> {
        let reply = self.request(Message::ControlBrainOptionsGet(nova_proto::ControlBrainOptionsGet {})).await?;
        if Envelope::new("", "", None, reply.clone()).refusal().is_none() {
            if let Message::ControlBrainOptionsResult(result) = reply { return Ok(result); }
        }
        Err(ClientError::Protocol("unexpected brain options reply".into()))
    }

    /// Select a brain model and thinking level.
    pub async fn brain_model_set(&self, provider: &str, model: &str, level: &str) -> Result<nova_proto::ControlBrainModel, ClientError> {
        let selection = nova_proto::ControlBrainModel { provider: provider.into(), model: model.into(), level: level.into() };
        let message = Message::ControlBrainModelSet(selection.clone());
        if let Some(code) = Envelope::new("", "", None, message.clone()).refusal() { return Err(refusal_error(code)); }
        let reply = self.request(message).await?;
        if Envelope::new("", "", None, reply.clone()).refusal().is_none() {
            if let Message::ControlBrainModelResult(result) = reply { return Ok(result); }
        }
        Err(ClientError::Protocol("unexpected brain model reply".into()))
    }

    /// Read the do not disturb state of this device.
    pub async fn quiet_get(&self) -> Result<nova_proto::QuietSnapshot, ClientError> {
        self.quiet_request(Message::ControlQuietGet(nova_proto::ControlQuietGet {})).await
    }

    /// Set manual quiet mode for the selected targets.
    pub async fn quiet_set(
        &self,
        targets: Vec<nova_proto::QuietTarget>,
        on: bool,
    ) -> Result<nova_proto::QuietSnapshot, ClientError> {
        self.quiet_request(Message::ControlQuietSetManual(nova_proto::ControlQuietSetManual {
            targets,
            on,
        })).await
    }

    /// Save a quiet schedule.
    pub async fn quiet_schedule_save(
        &self,
        schedule: nova_proto::QuietScheduleWire,
    ) -> Result<nova_proto::QuietSnapshot, ClientError> {
        self.quiet_request(Message::ControlQuietScheduleSave(
            nova_proto::ControlQuietScheduleSave { schedule },
        )).await
    }

    /// Remove a quiet schedule by its stable ID.
    pub async fn quiet_schedule_remove(
        &self,
        id: String,
    ) -> Result<nova_proto::QuietSnapshot, ClientError> {
        self.quiet_request(Message::ControlQuietScheduleRemove(
            nova_proto::ControlQuietScheduleRemove { id },
        )).await
    }

    async fn quiet_request(
        &self,
        message: Message,
    ) -> Result<nova_proto::QuietSnapshot, ClientError> {
        if let Some(code) = Envelope::new("", "", None, message.clone()).refusal() {
            return Err(refusal_error(code));
        }
        match self.request(message).await? {
            Message::ControlQuietResult(result) if !result.ok => Err(ClientError::Core {
                code: result.code.unwrap_or_else(|| "unknown".into()),
                message: result.message.unwrap_or_default(),
            }),
            Message::ControlQuietResult(result) => result.snapshot
                .ok_or_else(|| ClientError::Protocol("unexpected quiet reply".into())),
            _ => Err(ClientError::Protocol("unexpected quiet reply".into())),
        }
    }

    /// Read the core-wide avatar style.
    pub async fn style_get(&self) -> Result<nova_proto::StyleAvatar, ClientError> {
        self.style_request(Message::ControlStyleGet(nova_proto::ControlStyleGet {}), None).await
    }

    /// Change the core-wide avatar style.
    pub async fn style_set(&self, avatar: nova_proto::StyleAvatar) -> Result<nova_proto::StyleAvatar, ClientError> {
        self.style_request(Message::ControlStyleSet(nova_proto::ControlStyleSet { avatar }), Some(avatar)).await
    }

    async fn style_request(&self, message: Message, expected: Option<nova_proto::StyleAvatar>) -> Result<nova_proto::StyleAvatar, ClientError> {
        if let Some(code) = Envelope::new("", "", None, message.clone()).refusal() { return Err(refusal_error(code)); }
        let reply = self.request(message).await?;
        if let Message::ControlStyleResult(result) = reply {
            if expected.is_none_or(|value| value == result.avatar) { return Ok(result.avatar); }
        }
        Err(ClientError::Protocol("unexpected style reply".into()))
    }

    pub async fn skills_get(&self, name: Option<String>) -> Result<nova_proto::ControlSkillsResult, ClientError> {
        self.skills_request(Message::ControlSkillsGet(nova_proto::ControlSkillsGet { name })).await
    }

    pub async fn skill_set(&self, name: String, enabled: bool) -> Result<nova_proto::ControlSkillsResult, ClientError> {
        self.skills_request(Message::ControlSkillSet(nova_proto::ControlSkillSet { name, enabled })).await
    }

    pub async fn skill_delete(&self, name: String) -> Result<nova_proto::ControlSkillsResult, ClientError> {
        self.skills_request(Message::ControlSkillDelete(nova_proto::ControlSkillDelete { name })).await
    }

    async fn skills_request(&self, message: Message) -> Result<nova_proto::ControlSkillsResult, ClientError> {
        if let Some(code) = Envelope::new("", "", None, message.clone()).refusal() { return Err(refusal_error(code)); }
        let reply = self.request(message).await?;
        if Envelope::new("", "", None, reply.clone()).refusal().is_none() {
            if let Message::ControlSkillsResult(result) = reply { return Ok(result); }
        }
        Err(ClientError::Protocol("unexpected skills reply".into()))
    }

    pub async fn voice_devices(&self) -> Result<nova_proto::ControlVoiceDevicesResult, ClientError> {
        self.voice_devices_request(Message::ControlVoiceDevicesGet(nova_proto::ControlVoiceDevicesGet {})).await
    }

    pub async fn voice_group_put(&self, id: Option<String>, name: String, devices: Vec<String>) -> Result<nova_proto::ControlVoiceDevicesResult, ClientError> {
        self.voice_devices_request(Message::ControlVoiceGroupPut(nova_proto::ControlVoiceGroupPut { id, name, devices })).await
    }

    pub async fn voice_group_delete(&self, id: String) -> Result<nova_proto::ControlVoiceDevicesResult, ClientError> {
        self.voice_devices_request(Message::ControlVoiceGroupDelete(nova_proto::ControlVoiceGroupDelete { id })).await
    }

    async fn voice_devices_request(&self, message: Message) -> Result<nova_proto::ControlVoiceDevicesResult, ClientError> {
        if let Some(code) = Envelope::new("", "", None, message.clone()).refusal() { return Err(refusal_error(code)); }
        let reply = self.request(message).await?;
        if Envelope::new("", "", None, reply.clone()).refusal().is_none() {
            if let Message::ControlVoiceDevicesResult(result) = reply { return Ok(result); }
        }
        Err(ClientError::Protocol("unexpected voice devices reply".into()))
    }

    /// Read the installation's time-zone setting and effective zone.
    pub async fn time_zone_get(&self) -> Result<nova_proto::ControlTimeZoneResult, ClientError> {
        self.time_zone_request(Message::ControlTimeZoneGet(nova_proto::ControlTimeZoneGet {}), None).await
    }

    /// Set the installation's time-zone setting.
    pub async fn time_zone_set(&self, setting: String) -> Result<nova_proto::ControlTimeZoneResult, ClientError> {
        self.time_zone_request(Message::ControlTimeZoneSet(nova_proto::ControlTimeZoneSet { setting: setting.clone() }), Some(&setting)).await
    }

    async fn time_zone_request(&self, message: Message, expected: Option<&str>) -> Result<nova_proto::ControlTimeZoneResult, ClientError> {
        if let Some(code) = Envelope::new("", "", None, message.clone()).refusal() { return Err(refusal_error(code)); }
        let reply = self.request(message).await?;
        if Envelope::new("", "", None, reply.clone()).refusal().is_none() {
            if let Message::ControlTimeZoneResult(result) = reply {
                if expected.is_none_or(|value| value == result.setting) { return Ok(result); }
            }
        }
        Err(ClientError::Protocol("unexpected time zone reply".into()))
    }

    /// Read the installation's default location (empty when unset).
    pub async fn location(&self) -> Result<String, ClientError> {
        self.location_request(Message::ControlLocationGet(nova_proto::ControlLocationGet {}), None).await
    }

    /// Set or clear the installation's default location.
    pub async fn set_location(&self, location: &str) -> Result<String, ClientError> {
        let location = location.trim();
        self.location_request(Message::ControlLocationSet(nova_proto::ControlLocationSet { location: location.into() }), Some(location)).await
    }

    async fn location_request(&self, message: Message, expected: Option<&str>) -> Result<String, ClientError> {
        if let Some(code) = Envelope::new("", "", None, message.clone()).refusal() { return Err(refusal_error(code)); }
        let reply = self.request(message).await?;
        if Envelope::new("", "", None, reply.clone()).refusal().is_none() {
            if let Message::ControlLocationResult(result) = reply {
                if expected.is_none_or(|value| value == result.location) { return Ok(result.location); }
            }
        }
        Err(ClientError::Protocol("unexpected location reply".into()))
    }

    /// Read the core-wide brain persona.
    pub async fn settings_get(&self) -> Result<String, ClientError> {
        self.settings_request(Message::ControlSettingsGet(nova_proto::ControlSettingsGet {}), None).await
    }

    /// Set the core-wide brain persona.
    pub async fn settings_set(&self, persona: &str) -> Result<String, ClientError> {
        self.settings_request(Message::ControlSettingsSet(nova_proto::ControlSettingsSet { persona: persona.into() }), Some(persona)).await
    }

    async fn settings_request(&self, message: Message, expected: Option<&str>) -> Result<String, ClientError> {
        if let Some(code) = Envelope::new("", "", None, message.clone()).refusal() { return Err(refusal_error(code)); }
        let reply = self.request(message).await?;
        if Envelope::new("", "", None, reply.clone()).refusal().is_none() {
            if let Message::ControlSettingsResult(result) = reply {
                if expected.is_none_or(|value| value == result.persona) { return Ok(result.persona); }
            }
        }
        Err(ClientError::Protocol("unexpected settings reply".into()))
    }

    /// Fetch the active conversation snapshot and its turn watermark.
    pub async fn conversation_history(&self) -> Result<nova_proto::ControlConversationHistoryResult, ClientError> {
        match self.request(Message::ControlConversationHistory(nova_proto::ControlConversationHistory {})).await? {
            Message::ControlConversationHistoryResult(result) if nova_proto::valid_conversation_history(&result) => Ok(result),
            _ => Err(ClientError::Protocol("unexpected conversation history reply".into())),
        }
    }

    /// Fetch one page of Nova's brain conversations using an opaque cursor.
    pub async fn conversation_list(&self, cursor: Option<String>) -> Result<nova_proto::Value, ClientError> {
        self.conversation_request(Message::ControlBrainList(nova_proto::ControlBrainList { cursor })).await
    }

    /// Start a clean brain conversation.
    pub async fn conversation_new(&self) -> Result<nova_proto::Value, ClientError> {
        self.conversation_request(Message::ControlBrainNew(nova_proto::ControlBrainNew {})).await
    }

    /// Resume a brain conversation by opaque ID.
    pub async fn conversation_switch(&self, id: String) -> Result<nova_proto::Value, ClientError> {
        self.conversation_request(Message::ControlBrainSwitch(nova_proto::ControlBrainSwitch { id })).await
    }

    async fn conversation_request(&self, message: Message) -> Result<nova_proto::Value, ClientError> {
        if let Some(code) = Envelope::new("", "", None, message.clone()).refusal() {
            return Err(refusal_error(code));
        }
        let switch_id = match &message {
            Message::ControlBrainSwitch(request) => Some(request.id.clone()),
            _ => None,
        };
        let expected = match &message {
            Message::ControlBrainList(_) => "items",
            Message::ControlBrainNew(_) => "id",
            Message::ControlBrainSwitch(_) => "messages",
            _ => return Err(ClientError::Protocol("unexpected brain conversation request".into())),
        };
        match self.request(message).await? {
            Message::ControlBrainResult(mut r) if switch_id.is_some()
                && nova_proto::valid_brain_result(&r.result)
                && r.result.get("id").and_then(nova_proto::Value::as_str) == switch_id.as_deref() => {
                    if let Some(object) = r.result.as_object_mut() {
                        object.entry("messages").or_insert_with(|| nova_proto::Value::Array(vec![]));
                    }
                    Ok(r.result)
                },
            Message::ControlBrainResult(r) if switch_id.is_none()
                && nova_proto::valid_brain_result(&r.result)
                && r.result.get(expected).is_some()
                && (expected != "id" || r.result.as_object().is_some_and(|o| o.len() == 1)) => Ok(r.result),
            _ => Err(ClientError::Protocol("unexpected brain conversation reply".into())),
        }
    }

    pub async fn session_list(
        &self,
        node: &str,
    ) -> Result<nova_proto::SessionListResult, ClientError> {
        match self
            .request(Message::ControlSessionList(
                nova_proto::ControlSessionList { node: node.into() },
            ))
            .await?
        {
            Message::ControlSessionListResult(r) => Ok(r),
            _ => Err(ClientError::Protocol(
                "unexpected session list reply".into(),
            )),
        }
    }
    pub async fn session_read(
        &self,
        node: &str,
        session: &str,
        since: Option<u64>,
        max: Option<u32>,
    ) -> Result<nova_proto::SessionReadResult, ClientError> {
        match self
            .request(Message::ControlSessionRead(
                nova_proto::ControlSessionRead {
                    node: node.into(),
                    request: nova_proto::SessionRead {
                        session: session.into(),
                        since_seq: since,
                        max,
                    },
                },
            ))
            .await?
        {
            Message::ControlSessionReadResult(r) => Ok(r),
            _ => Err(ClientError::Protocol(
                "unexpected session read reply".into(),
            )),
        }
    }
    pub async fn session_send(
        &self,
        node: &str,
        session: &str,
        text: &str,
    ) -> Result<nova_proto::SessionSendResult, ClientError> {
        match self
            .request(Message::ControlSessionSend(
                nova_proto::ControlSessionSend {
                    node: node.into(),
                    request: nova_proto::SessionSend {
                        session: session.into(),
                        message: text.into(),
                    },
                },
            ))
            .await?
        {
            Message::ControlSessionSendResult(r) => Ok(r),
            _ => Err(ClientError::Protocol(
                "unexpected session send reply".into(),
            )),
        }
    }
    pub async fn session_answer(
        &self,
        node: &str,
        session: &str,
        question_id: &str,
        answer: Answer,
    ) -> Result<nova_proto::SessionAnswerResult, ClientError> {
        let (confirmed, value, cancelled) = match answer {
            Answer::Yes => (Some(true), None, None),
            Answer::No => (Some(false), None, None),
            Answer::Value(s) => (None, Some(s), None),
            Answer::Cancel => (None, None, Some(true)),
        };
        match self
            .request(Message::ControlSessionAnswer(
                nova_proto::ControlSessionAnswer {
                    node: node.into(),
                    request: nova_proto::SessionAnswer { following: vec![],
                        session: session.into(),
                        question: question_id.into(),
                        confirmed,
                        value,
                        values: None,
                        cancelled,
                    },
                },
            ))
            .await?
        {
            Message::ControlSessionAnswerResult(r) => Ok(r),
            _ => Err(ClientError::Protocol(
                "unexpected session answer reply".into(),
            )),
        }
    }
    pub async fn session_open(
        &self,
        node: &str,
        cwd: &str,
        title: Option<String>,
        prompt: Option<String>,
    ) -> Result<nova_proto::SessionOpenResult, ClientError> {
        match self
            .request(Message::ControlSessionOpen(
                nova_proto::ControlSessionOpen {
                    node: node.into(),
                    request: nova_proto::SessionOpen {
                        cwd: cwd.into(),
                        title,
                        prompt,
                    },
                },
            ))
            .await?
        {
            Message::ControlSessionOpenResult(r) => Ok(r),
            _ => Err(ClientError::Protocol(
                "unexpected session open reply".into(),
            )),
        }
    }
    pub async fn session_close(
        &self,
        node: &str,
        session: &str,
    ) -> Result<nova_proto::SessionCloseResult, ClientError> {
        match self
            .request(Message::ControlSessionClose(
                nova_proto::ControlSessionClose {
                    node: node.into(),
                    request: nova_proto::SessionClose {
                        session: session.into(),
                    },
                },
            ))
            .await?
        {
            Message::ControlSessionCloseResult(r) => Ok(r),
            _ => Err(ClientError::Protocol(
                "unexpected session close reply".into(),
            )),
        }
    }
    pub fn connection_state(&self) -> watch::Receiver<ConnState> {
        self.state.clone()
    }
    pub fn subscribe_attention(&self) -> broadcast::Receiver<AttentionChanged> {
        self.attention.subscribe()
    }
    /// Observe the latest desktop snapshot, including reconnect synchronization.
    pub fn subscribe_desktop(&self) -> watch::Receiver<nova_proto::ControlDesktopChanged> { self.desktop.clone() }
    pub fn desktop_snapshot(&self) -> nova_proto::ControlDesktopChanged { self.desktop.borrow().clone() }
    pub async fn desktop_answer(&self, request_id: u64, accept: bool) -> Result<(), ClientError> {
        self.desktop_command(Message::ControlDesktopAnswer(nova_proto::ControlDesktopAnswer { request_id, accept })).await
    }
    pub async fn desktop_dequeue(&self, queue_id: u64) -> Result<(), ClientError> {
        self.desktop_command(Message::ControlDesktopDequeue(nova_proto::ControlDesktopDequeue { queue_id })).await
    }
    pub async fn desktop_stop(&self, node: Option<String>) -> Result<(), ClientError> {
        self.desktop_command(Message::ControlDesktopStop(nova_proto::ControlDesktopStop { node })).await
    }
    async fn desktop_command(&self, message: Message) -> Result<(), ClientError> {
        if let Some(code) = Envelope::new("", "", None, message.clone()).refusal() { return Err(refusal_error(code)); }
        match self.request(message).await? {
            Message::ControlDesktopChanged(_) => Ok(()),
            _ => Err(ClientError::Protocol("unexpected desktop reply".into())),
        }
    }
    /// List file destinations visible to this control.
    pub async fn file_targets(&self) -> Result<nova_proto::ControlFilesTargetsResult, ClientError> {
        match self.request(Message::ControlFilesTargets(nova_proto::ControlFilesTargets {})).await? {
            Message::ControlFilesTargetsResult(result) => Ok(result),
            _ => Err(ClientError::Protocol("unexpected file targets reply".into())),
        }
    }

    /// Fetch a conversation image into a stable, atomically written local cache.
    pub async fn attachment_cached(&self, path: &str, cache_dir: &Path) -> Result<std::path::PathBuf, ClientError> {
        let ext = Path::new(path).extension().and_then(|v| v.to_str()).unwrap_or("").to_ascii_lowercase();
        let mime = match ext.as_str() { "png" => "image/png", "jpg" | "jpeg" => "image/jpeg", "gif" => "image/gif", "webp" => "image/webp", _ => return Err(ClientError::InvalidInput("invalid image extension".into())) };
        let hash: String = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, path.as_bytes()).as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let name = format!("{hash}.{ext}");
        let target = cache_dir.join(&name);
        if target.is_file() { return Ok(target); }
        let mut bytes = Vec::new();
        let mut expected_size = None;
        loop {
            let message = self.request(Message::ControlFilesAttachmentRead(nova_proto::ControlFilesAttachmentRead { path:path.into(), offset:bytes.len() as u64 })).await?;
            let Message::ControlFilesAttachmentResult(result) = message else { return Err(ClientError::Protocol("unexpected attachment reply".into())) };
            if !result.ok { return Err(ClientError::Protocol(result.error.unwrap_or_else(|| "Adjunto no disponible".into()))); }
            let size = result.size.filter(|size| *size <= 20 * 1024 * 1024).ok_or_else(|| ClientError::Protocol("invalid attachment size".into()))?;
            if expected_size.is_some_and(|expected| expected != size) || result.mime.as_deref() != Some(mime) { return Err(ClientError::Protocol("inconsistent attachment metadata".into())); }
            expected_size = Some(size);
            let data = result.data.ok_or_else(|| ClientError::Protocol("missing attachment data".into()))?;
            if data.len() > nova_proto::MAX_FILE_CHUNK_SIZE.div_ceil(3) * 4 { return Err(ClientError::Protocol("attachment chunk too large".into())); }
            let chunk = crate::received::decode_base64(&data).map_err(|e| ClientError::Protocol(e.to_string()))?;
            if chunk.len() > nova_proto::MAX_FILE_CHUNK_SIZE || bytes.len() as u64 + chunk.len() as u64 > size || (chunk.is_empty() && bytes.len() as u64 != size) { return Err(ClientError::Protocol("invalid attachment chunk".into())); }
            bytes.extend_from_slice(&chunk);
            if bytes.len() as u64 == size { break; }
        }
        let dir = cache_dir.to_path_buf();
        tokio::task::spawn_blocking(move || crate::save_bytes_in(&dir, &name, &bytes)).await.map_err(|e| ClientError::Protocol(e.to_string()))?.map_err(upload_io)?;
        Ok(target)
    }

    /// Observe files verified and received during this client session.
    pub fn subscribe_received_files(&self) -> watch::Receiver<Vec<crate::ReceivedFile>> { self.received_files.clone() }
    pub fn received_files_snapshot(&self) -> Vec<crate::ReceivedFile> { self.received_files.borrow().clone() }

    /// Observe the latest status of each outgoing transfer.
    pub fn subscribe_outgoing(&self) -> watch::Receiver<Vec<OutgoingFile>> { self.outgoing.prune(); self.outgoing.tx.subscribe() }
    pub fn outgoing_snapshot(&self) -> Vec<OutgoingFile> { self.outgoing.prune(); self.outgoing.tx.borrow().clone() }
    /// Observe the negotiated secret capability and its latest snapshot.
    pub fn subscribe_secrets(&self) -> watch::Receiver<SecretSnapshot> { self.secrets.clone() }
    pub fn secrets_snapshot(&self) -> SecretSnapshot { self.secrets.borrow().clone() }
    pub async fn secret_list(&self) -> Result<nova_proto::ControlSecretResult, ClientError> {
        self.secret_request(Message::ControlSecretList(nova_proto::ControlSecretList {})).await
    }
    pub async fn secret_upsert(&self, create: bool, name: String, value: Option<String>, destinations: Vec<String>) -> Result<nova_proto::ControlSecretResult, ClientError> {
        let submitted = value.clone();
        let result = self.secret_request(Message::ControlSecretUpsert(nova_proto::ControlSecretUpsert { create, name, value, destinations })).await;
        let contains_value = |text: &str| submitted.as_deref().is_some_and(|value| !value.is_empty() && text.contains(value));
        match result {
            Ok(mut result) => {
                if result.error.as_ref().is_some_and(|error| contains_value(&error.code) || contains_value(&error.message)) {
                    result.error = Some(nova_proto::ScheduleError { code: "secret_error".into(), message: "No se pudo guardar el secreto".into() });
                }
                Ok(result)
            }
            Err(ClientError::Core { ref code, ref message }) if contains_value(code) || contains_value(message) => Err(ClientError::Protocol("No se pudo guardar el secreto".into())),
            Err(ClientError::Protocol(ref message)) if contains_value(message) => Err(ClientError::Protocol("No se pudo guardar el secreto".into())),
            other => other,
        }
    }
    pub async fn secret_delete(&self, name: &str) -> Result<nova_proto::ControlSecretResult, ClientError> {
        self.secret_request(Message::ControlSecretDelete(nova_proto::ControlSecretDelete { name: name.into() })).await
    }
    async fn secret_request(&self, message: Message) -> Result<nova_proto::ControlSecretResult, ClientError> {
        if !matches!(*self.state.borrow(), ConnState::Connected) { return Err(ClientError::Offline); }
        if !self.secrets.borrow().supported { return Err(ClientError::SecretsUnsupported); }
        let epoch = (*self.voice_epoch.borrow()).ok_or(ClientError::Offline)?;
        match self.request_in_epoch(message, Some(epoch)).await? {
            Message::ControlSecretResult(result) => Ok(result),
            _ => Err(ClientError::Protocol("unexpected secret reply".into())),
        }
    }
    /// Observe MCP servers, refreshed on connect and on changes.
    pub fn subscribe_mcp(&self) -> watch::Receiver<Vec<nova_proto::McpServer>> { self.mcp.clone() }
    pub fn mcp_snapshot(&self) -> Vec<nova_proto::McpServer> { self.mcp.borrow().clone() }
    pub async fn mcp_list(&self) -> Result<nova_proto::ControlMcpResult, ClientError> {
        self.mcp_request(Message::ControlMcpList(nova_proto::ControlMcpList {})).await
    }
    pub async fn mcp_upsert(&self, server: nova_proto::Value) -> Result<nova_proto::ControlMcpResult, ClientError> {
        self.mcp_request(Message::ControlMcpUpsert(nova_proto::ControlMcpUpsert { server })).await
    }
    pub async fn mcp_delete(&self, id: &str) -> Result<nova_proto::ControlMcpResult, ClientError> {
        self.mcp_request(Message::ControlMcpDelete(nova_proto::ControlMcpId { id:id.into() })).await
    }
    pub async fn mcp_test(&self, id: &str) -> Result<nova_proto::ControlMcpResult, ClientError> {
        self.mcp_request(Message::ControlMcpTest(nova_proto::ControlMcpId { id:id.into() })).await
    }
    async fn mcp_request(&self, message: Message) -> Result<nova_proto::ControlMcpResult, ClientError> {
        match self.request(message).await? {
            Message::ControlMcpResult(result) => Ok(result),
            _ => Err(ClientError::Protocol("unexpected MCP reply".into())),
        }
    }
    /// Observe email accounts, refreshed on connect and on changes.
    pub fn subscribe_email(&self) -> watch::Receiver<Vec<nova_proto::EmailAccount>> { self.email.clone() }
    pub fn email_snapshot(&self) -> Vec<nova_proto::EmailAccount> { self.email.borrow().clone() }
    pub async fn email_accounts(&self) -> Result<nova_proto::ControlEmailResult, ClientError> {
        self.email_request(Message::ControlEmailAccounts(nova_proto::ControlEmailAccounts {})).await
    }
    pub async fn email_upsert(&self, account: nova_proto::Value) -> Result<nova_proto::ControlEmailResult, ClientError> {
        self.email_request(Message::ControlEmailUpsert(nova_proto::ControlEmailUpsert { account })).await
    }
    pub async fn email_delete(&self, id: &str) -> Result<nova_proto::ControlEmailResult, ClientError> {
        self.email_request(Message::ControlEmailDelete(nova_proto::ControlEmailId { id:id.into() })).await
    }
    pub async fn email_test(&self, id: &str) -> Result<nova_proto::ControlEmailResult, ClientError> {
        self.email_request(Message::ControlEmailTest(nova_proto::ControlEmailId { id:id.into() })).await
    }
    async fn email_request(&self, message: Message) -> Result<nova_proto::ControlEmailResult, ClientError> {
        match self.request(message).await? {
            Message::ControlEmailResult(result) => Ok(result),
            _ => Err(ClientError::Protocol("unexpected email reply".into())),
        }
    }
    /// Observe the latest schedule snapshot, including reconnect synchronization.
    pub fn subscribe_schedule(&self) -> watch::Receiver<Vec<nova_proto::ScheduleTask>> { self.schedule.clone() }
    pub fn schedule_snapshot(&self) -> Vec<nova_proto::ScheduleTask> { self.schedule.borrow().clone() }
    pub async fn schedule_list(&self) -> Result<nova_proto::ControlScheduleResult, ClientError> {
        self.schedule_request(Message::ControlScheduleList(nova_proto::ControlScheduleList {})).await
    }
    pub async fn schedule_upsert(&self, task: nova_proto::Value) -> Result<nova_proto::ControlScheduleResult, ClientError> {
        self.schedule_request(Message::ControlScheduleUpsert(nova_proto::ControlScheduleUpsert { task })).await
    }
    pub async fn schedule_delete(&self, id: &str) -> Result<nova_proto::ControlScheduleResult, ClientError> {
        self.schedule_request(Message::ControlScheduleDelete(nova_proto::ControlScheduleId { id: id.into() })).await
    }
    pub async fn schedule_enable(&self, id: &str, enabled: bool) -> Result<nova_proto::ControlScheduleResult, ClientError> {
        self.schedule_request(Message::ControlScheduleEnable(nova_proto::ControlScheduleEnable { id: id.into(), enabled })).await
    }
    pub async fn schedule_run_now(&self, id: &str) -> Result<nova_proto::ControlScheduleResult, ClientError> {
        self.schedule_request(Message::ControlScheduleRunNow(nova_proto::ControlScheduleId { id: id.into() })).await
    }
    pub async fn schedule_runs(&self, id: &str, limit: Option<u32>) -> Result<nova_proto::ControlScheduleResult, ClientError> {
        self.schedule_request(Message::ControlScheduleRuns(nova_proto::ControlScheduleRuns { id: id.into(), limit })).await
    }
    async fn schedule_request(&self, message: Message) -> Result<nova_proto::ControlScheduleResult, ClientError> {
        match self.request(message).await? {
            Message::ControlScheduleResult(result) => Ok(result),
            _ => Err(ClientError::Protocol("unexpected schedule reply".into())),
        }
    }
    /// Subscribe to unsolicited chat events. Lagging receivers miss events and
    /// receive `broadcast::error::RecvError::Lagged`.
    pub fn subscribe_chat_push(&self) -> broadcast::Receiver<ChatPush> {
        self.chat_push.subscribe()
    }

    /// Subscribe to the shared turn stream; lagging receivers miss events.
    pub fn subscribe_turns(&self) -> broadcast::Receiver<nova_proto::ControlTurnEvent> {
        self.turns.subscribe()
    }

    /// Subscribe to conversation-change pushes; lagging receivers miss events.
    pub fn subscribe_conversation(&self) -> broadcast::Receiver<nova_proto::ControlConversationChanged> {
        self.conversation.subscribe()
    }

    /// Subscribe to persona changes; lagging receivers miss events.
    /// Subscribe to unsolicited brain model changes.
    pub fn subscribe_brain_model(&self) -> broadcast::Receiver<nova_proto::ControlBrainModel> {
        self.brain_model.subscribe()
    }

    /// Subscribe to unsolicited quiet state changes.
    pub fn subscribe_quiet(&self) -> broadcast::Receiver<nova_proto::ControlQuietChanged> {
        self.quiet.subscribe()
    }

    pub fn subscribe_style(&self) -> broadcast::Receiver<nova_proto::ControlStyleChanged> {
        self.style.subscribe()
    }

    pub fn subscribe_voice_devices(&self) -> broadcast::Receiver<nova_proto::ControlVoiceDevicesResult> {
        self.voice_devices.subscribe()
    }
    pub fn subscribe_time_zone(&self) -> broadcast::Receiver<nova_proto::ControlTimeZoneChanged> {
        self.time_zone.subscribe()
    }
    pub fn subscribe_location(&self) -> broadcast::Receiver<nova_proto::ControlLocationChanged> {
        self.location.subscribe()
    }

    pub fn subscribe_settings(&self) -> broadcast::Receiver<nova_proto::ControlSettingsChanged> {
        self.settings.subscribe()
    }

    /// Subscribe to voice events; lagging receivers miss events.
    pub fn subscribe_voice(&self) -> broadcast::Receiver<VoiceEvent> { self.voice.subscribe() }

    /// Start listening in PCM16 mono at 16 kHz.
    pub async fn listen_start(&self, max_ms: Option<u32>) -> Result<nova_proto::ControlListenAccept, ClientError> {
        match self.request(Message::ControlListenStart(nova_proto::ControlListenStart { format: "pcm16".into(), rate: SAMPLE_RATE, channels: 1, max_ms, wake: false })).await? {
            Message::ControlListenAccept(result) => Ok(result),
            Message::ControlListenReject(reject) => {
                use nova_proto::ControlListenRejectReason::*;
                let code = match reject.reason { Busy => "busy", SttUnavailable => "stt_unavailable", RateLimited => "rate_limited", Muted => "muted", Unauthorized => "unauthorized", Unsupported => "unsupported", Unknown => "unknown" };
                Err(ClientError::Core { code: code.into(), message: format!("listen rejected: {code}") })
            }
            _ => Err(ClientError::Protocol("unexpected listen reply".into())),
        }
    }
    async fn voice_cmd(&self, kind: VoiceCmdKind) -> Result<(), ClientError> {
        let mut current = self.voice_epoch.clone();
        let epoch = (*current.borrow_and_update()).ok_or(ClientError::Offline)?;
        let (ack, result) = oneshot::channel();
        tokio::select! {
            sent = self.voice_cmds.send(VoiceCmd { epoch, kind, ack }) => sent.map_err(|_| ClientError::Offline)?,
            _ = current.wait_for(|value| *value != Some(epoch)) => return Err(ClientError::Offline),
        }
        tokio::select! {
            result = result => result.map_err(|_| ClientError::Offline)?,
            _ = current.wait_for(|value| *value != Some(epoch)) => Err(ClientError::Offline),
        }
    }
    /// Send at most one second of PCM16, returning the next sequence number.
    pub async fn send_audio(&self, stream_id: u32, seq: u32, pcm: &[i16], last: bool) -> Result<u32, ClientError> {
        if pcm.len() > SAMPLE_RATE as usize {
            return Err(ClientError::InvalidInput("audio exceeds one second".into()));
        }
        let (frames, next) = voice_frames(stream_id, seq, pcm, last)?;
        self.voice_cmd(VoiceCmdKind::Frames(frames)).await?;
        Ok(next)
    }
    async fn voice_message(&self, message: Message) -> Result<(), ClientError> {
        self.voice_cmd(VoiceCmdKind::Msg(message)).await
    }
    /// Set spoken replies; asynchronous errors arrive as `VoiceRejected`.
    pub async fn set_voice(&self, speak: bool) -> Result<(), ClientError> { self.voice_message(Message::ControlVoiceSet(nova_proto::ControlVoiceSet { speak })).await }
    pub async fn listen_cancel(&self, stream_id: u32) -> Result<(), ClientError> { self.voice_message(Message::ControlListenCancel(nova_proto::ControlListenCancel { stream_id })).await }
    pub async fn speak_cancel(&self, stream_id: u32) -> Result<(), ClientError> { self.voice_message(Message::ControlSpeakCancel(nova_proto::ControlSpeakCancel { stream_id })).await }
    pub async fn speak_done(&self, stream_id: u32) -> Result<(), ClientError> { self.voice_message(Message::ControlSpeakDone(nova_proto::ControlSpeakDone { stream_id })).await }

    /// Queue cancellation by shared turn ID (minor 8 or later).
    pub async fn cancel_turn(&self, turn_id: u64) -> Result<(), ClientError> {
        if !matches!(*self.state.borrow(), ConnState::Connected) {
            return Err(ClientError::Offline);
        }
        self.cancellations.send(Cancel::Turn(turn_id)).await.map_err(|_| ClientError::Offline)
    }

    /// Queue a best-effort activity signal; older cores silently ignore it.
    pub async fn presence(&self, active: bool) {
        if matches!(*self.state.borrow(), ConnState::Connected) {
            let _ = self.presence.send(active).await;
        }
    }

    /// Send a file, retaining its transfer ID across a disconnected retry.
    pub async fn send_file(&self, path: &Path, to: nova_proto::FileParty, dest_path: Option<String>, conversation: Option<String>, session: Option<String>, note: Option<String>, progress: impl Fn(u64, u64)) -> Result<String, ClientError> {
        let dest_path = if session.is_some() { None } else { dest_path };
        if !nova_proto::valid_file_party(&to) || dest_path.as_deref().is_some_and(|p| !nova_proto::valid_file_path(p)) || session.as_deref().is_some_and(|s| !nova_proto::valid_file_session(s)) || note.as_deref().is_some_and(|n| !nova_proto::valid_file_note(n)) {
            return Err(ClientError::InvalidInput("invalid file destination".into()));
        }
        let source = path.to_path_buf();
        let (mut file, key, name, hash) = tokio::task::spawn_blocking(move || prepare_upload(source))
            .await.map_err(|e| ClientError::Protocol(e.to_string()))??;
        let transfer_key = TransferKey { source: key.clone(), kind: to.kind, party_id: to.id.clone(), dest_path: dest_path.clone(), session: session.clone(), note: note.clone() };
        // Serialize retries of the same transfer without blocking unrelated uploads.
        let (id, _gate) = loop {
            let (id, gate) = {
                let mut transfers = self.uploads.lock().await;
                if let Some(slot) = transfers.get(&transfer_key) {
                    (slot.id.clone(), slot.gate.clone())
                } else {
                    let id = next_id()?;
                    let gate = Arc::new(tokio::sync::Mutex::new(()));
                    transfers.insert(transfer_key.clone(), UploadSlot { id: id.clone(), gate: gate.clone() });
                    (id, gate)
                }
            };
            let guard = gate.clone().lock_owned().await;
            let current = self.uploads.lock().await.get(&transfer_key).is_some_and(|slot| Arc::ptr_eq(&slot.gate, &gate));
            if current { break (id, guard); }
        };
        self.outgoing.update(|items| {
            let item = OutgoingFile { status: nova_proto::FileStatus { transfer_id:id.clone(), state:"sending".into(), path:None, error:None }, name:Some(name.clone()), to:Some(to.clone()) };
            if let Some(existing) = items.iter_mut().find(|item| item.status.transfer_id == id) { *existing = item; } else { items.push(item); }
            true
        });
        let mut guard = OutgoingGuard { outgoing: self.outgoing.clone(), id: id.clone(), armed: true };
        let offer = nova_proto::FileOffer {
            transfer_id: id.clone(), name, size: key.size, sha256: hash,
            mime: upload_mime(path).into(),
            from: nova_proto::FileParty { kind: nova_proto::FilePartyKind::Control, id: Some(self.device_id.clone()) },
            to, path: dest_path, conversation, session, note,
        };
        let mut terminal = false;
        let result = async {
        let mut offset = match self.request(Message::FileOffer(offer)).await? {
            Message::FileAccept(a) if a.transfer_id == id && a.offset <= key.size => a.offset,
            Message::FileReject(r) if r.transfer_id == id => { terminal = true; return Err(ClientError::Core { code: r.code, message: r.message }); },
            _ => return Err(ClientError::Protocol("invalid file accept".into())),
        };
        progress(offset, key.size);
        while offset < key.size {
            let end = (offset + nova_proto::MAX_FILE_CHUNK_SIZE as u64).min(key.size);
            let start = offset;
            let (returned_file, data) = tokio::task::spawn_blocking(move || -> Result<_, ClientError> {
                use std::io::{Read, Seek, SeekFrom};
                file.seek(SeekFrom::Start(start)).map_err(upload_io)?;
                let mut data = vec![0; (end - start) as usize];
                file.read_exact(&mut data).map_err(upload_io)?;
                Ok((file, data))
            }).await.map_err(|e| ClientError::Protocol(e.to_string()))??;
            file = returned_file;
            let chunk = nova_proto::FileChunk { transfer_id: id.clone(), offset, data: encode_file_data(&data) };
            match self.request(Message::FileChunk(chunk)).await? {
                Message::FileAck(ack) if ack.transfer_id == id && ack.offset == end => offset = end,
                Message::FileReject(r) if r.transfer_id == id => { terminal = true; return Err(ClientError::Core { code: r.code, message: r.message }); },
                _ => return Err(ClientError::Protocol("invalid file acknowledgement".into())),
            }
            progress(offset, key.size);
        }
        let metadata = file.metadata().map_err(upload_io)?;
        if metadata.len() != key.size || metadata.modified().map_err(upload_io)? != key.modified {
            return Err(ClientError::InvalidInput("file changed during upload".into()));
        }
        match self.request(Message::FileDone(nova_proto::FileDone { transfer_id: id.clone() })).await? {
            Message::FileResult(result) if result.transfer_id == id && result.ok => { terminal = true; Ok(id.clone()) }
            Message::FileResult(result) if result.transfer_id == id => { terminal = true; Err(ClientError::Protocol(result.error.unwrap_or_else(|| "file transfer failed".into()))) }
            Message::FileReject(r) if r.transfer_id == id => { terminal = true; Err(ClientError::Core { code: r.code, message: r.message }) },
            _ => Err(ClientError::Protocol("invalid file result".into())),
        }
        }.await;
        if terminal {
            let mut transfers = self.uploads.lock().await;
            if transfers.get(&transfer_key).is_some_and(|slot| slot.id == id) { transfers.remove(&transfer_key); }
        }
        self.outgoing.update(|items| {
            let Some(item) = items.iter_mut().find(|item| item.status.transfer_id == id) else { return false; };
            if item.status.state != "sending" { return false; }
            match &result {
                Ok(_) => item.status.state = "pending".into(),
                Err(error) => { item.status.state = "failed".into(); item.status.error = Some(error.to_string()); }
            }
            true
        });
        guard.armed = false;
        result
    }

    async fn request(&self, message: Message) -> Result<Message, ClientError> {
        self.request_in_epoch(message, None).await
    }
    async fn request_in_epoch(&self, message: Message, epoch: Option<u64>) -> Result<Message, ClientError> {
        if !matches!(*self.state.borrow(), ConnState::Connected) {
            return Err(ClientError::Offline);
        }
        let (tx, rx) = oneshot::channel();
        tokio::time::timeout(Duration::from_secs(75), async {
            self.requests
                .send(Request {
                    epoch,
                    id: None,
                    message,
                    reply: Reply::Single(tx),
                })
                .await
                .map_err(|_| ClientError::Offline)?;
            rx.await.map_err(|_| ClientError::Offline)?
        })
        .await
        .map_err(|_| ClientError::Timeout)?
    }
    pub async fn attention_list(&self, all: bool) -> Result<AttentionList, ClientError> {
        match self
            .request(Message::ControlAttentionList(ControlAttentionList {
                all: Some(all),
            }))
            .await?
        {
            Message::ControlAttentionListResult(list) => Ok(list),
            _ => Err(ClientError::Protocol(
                "unexpected attention list reply".into(),
            )),
        }
    }
    pub async fn attention_answer(&self, id: i64, value: String, values: Option<Vec<String>>,
        following: Vec<nova_proto::QuestionAnswer>) -> Result<(), ClientError> {
        attention_answer_result(self.request(Message::ControlAttentionAnswer(
            nova_proto::ControlAttentionAnswer { following, attention_id: id, value, values },
        )).await?)
    }
    pub async fn attention_resolve(
        &self,
        id: i64,
        note: Option<String>,
        dismiss: bool,
    ) -> Result<(), ClientError> {
        attention_resolve_result(
            self.request(Message::ControlAttentionResolve(ControlAttentionResolve {
                attention_id: id,
                note,
                dismiss: Some(dismiss),
            }))
            .await?,
        )
    }
}


#[derive(Clone, Hash, PartialEq, Eq)]
struct UploadKey { path: std::path::PathBuf, size: u64, modified: SystemTime }

#[derive(Clone, PartialEq, Eq)]
struct TransferKey {
    source: UploadKey,
    kind: nova_proto::FilePartyKind,
    party_id: Option<String>,
    dest_path: Option<String>,
    session: Option<String>,
    note: Option<String>,
}

// FilePartyKind does not implement Hash in the protocol crate.
impl std::hash::Hash for TransferKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.source.hash(state);
        std::mem::discriminant(&self.kind).hash(state);
        self.party_id.hash(state);
        self.dest_path.hash(state);
        self.session.hash(state);
        self.note.hash(state);
    }
}

struct UploadSlot { id: String, gate: Arc<tokio::sync::Mutex<()>> }

fn upload_io(error: std::io::Error) -> ClientError { ClientError::InvalidInput(error.to_string()) }

fn prepare_upload(path: std::path::PathBuf) -> Result<(std::fs::File, UploadKey, String, String), ClientError> {
    use std::io::Read;
    let name = path.file_name().and_then(|n| n.to_str()).filter(|n| nova_proto::valid_file_name(n))
        .ok_or_else(|| ClientError::InvalidInput("invalid file name".into()))?.to_owned();
    let mut file = std::fs::File::open(&path).map_err(upload_io)?;
    let metadata = file.metadata().map_err(upload_io)?;
    if !metadata.is_file() || !nova_proto::valid_file_size(metadata.len()) {
        return Err(ClientError::InvalidInput("file must be regular and at most 100 MiB".into()));
    }
    let key = UploadKey { path, size: metadata.len(), modified: metadata.modified().map_err(upload_io)? };
    let mut digest = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
    let mut count = 0u64; let mut buffer = [0u8; 65536];
    loop {
        let n = file.read(&mut buffer).map_err(upload_io)?;
        if n == 0 { break; }
        count += n as u64;
        if count > key.size { return Err(ClientError::InvalidInput("file changed during hashing".into())); }
        digest.update(&buffer[..n]);
    }
    let after = file.metadata().map_err(upload_io)?;
    if count != key.size || after.len() != key.size || after.modified().map_err(upload_io)? != key.modified {
        return Err(ClientError::InvalidInput("file changed during hashing".into()));
    }
    let hash = digest.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect();
    Ok((file, key, name, hash))
}

fn upload_mime(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "pdf" => "application/pdf", "png" => "image/png", "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif", "webp" => "image/webp", "txt" => "text/plain", "csv" => "text/csv", "json" => "application/json",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "doc" => "application/msword", "xls" => "application/vnd.ms-excel", "ppt" => "application/vnd.ms-powerpoint",
        "odt" => "application/vnd.oasis.opendocument.text", "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "odp" => "application/vnd.oasis.opendocument.presentation", "zip" => "application/zip", "mp4" => "video/mp4",
        "mp3" => "audio/mpeg", _ => "application/octet-stream",
    }
}

// File chunks use standard padded base64 on the JSON wire.
fn encode_file_data(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let a = chunk[0]; let b = *chunk.get(1).unwrap_or(&0); let c = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(a >> 2) as usize] as char);
        out.push(TABLE[(((a & 3) << 4) | (b >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[(((b & 15) << 2) | (c >> 6)) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(c & 63) as usize] as char } else { '=' });
    }
    out
}

fn voice_frames(stream_id: u32, seq: u32, pcm: &[i16], last: bool) -> Result<(Vec<nova_proto::Frame>, u32), ClientError> {
    let count = if pcm.is_empty() { usize::from(last) } else { pcm.len().div_ceil(FRAME_SAMPLES) };
    let next = seq.checked_add(count as u32).ok_or_else(|| ClientError::Protocol("audio sequence overflow".into()))?;
    // LAST belongs only to the final chunk; an empty final input still closes the stream.
    let mut frames: Vec<_> = pcm.chunks(FRAME_SAMPLES).enumerate().map(|(i, chunk)| nova_proto::Frame {
        kind: nova_proto::FrameKind::Audio, stream_id, seq: seq + i as u32,
        last: last && i + 1 == count, payload: chunk.iter().flat_map(|sample| sample.to_le_bytes()).collect(),
    }).collect();
    if pcm.is_empty() && last { frames.push(nova_proto::Frame { kind: nova_proto::FrameKind::Audio, stream_id, seq, last: true, payload: vec![] }); }
    Ok((frames, next))
}

/// Append a validated optional endpoint after the addresses from the signed bundle.
pub fn ordered_core_addresses(paired: &[String], alternative: Option<&str>) -> Result<Vec<String>, ClientError> {
    let mut addresses = paired.to_vec();
    if let Some(addr) = alternative.filter(|s| !s.is_empty()) {
        let (host, port) = addr.rsplit_once(':').ok_or_else(|| ClientError::InvalidInput("invalid core address".into()))?;
        let host_valid = if let Some(ip) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            ip.parse::<std::net::Ipv6Addr>().is_ok()
        } else if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            host.parse::<std::net::Ipv4Addr>().is_ok()
        } else {
            !host.is_empty() && host.len() <= 253 && host.split('.').all(|label| !label.is_empty() && label.len() <= 63 && !label.starts_with('-') && !label.ends_with('-') && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        };
        if !host_valid || port.parse::<u16>().ok().filter(|p| *p != 0).is_none() {
            return Err(ClientError::InvalidInput("invalid core address".into()));
        }
        if !addresses.iter().any(|existing| existing == addr) { addresses.push(addr.to_owned()); }
    }
    Ok(addresses)
}

fn address_host(addr: &str) -> Option<&str> {
    let (host, port) = addr.rsplit_once(':')?;
    if host.is_empty() || port.parse::<u16>().ok().filter(|p| *p != 0).is_none() {
        return None;
    }
    Some(
        host.strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host),
    )
}

fn attention_answer_result(message: Message) -> Result<(), ClientError> {
    match message {
        Message::ControlAttentionAnswerResult(result) if result.ok => Ok(()),
        Message::ControlAttentionAnswerResult(_) => Err(ClientError::Core {
            code: "refused".into(), message: "core refused the attention answer".into(),
        }),
        _ => Err(ClientError::Protocol("unexpected attention answer reply".into())),
    }
}

fn attention_resolve_result(message: Message) -> Result<(), ClientError> {
    match message {
        Message::ControlAttentionResolveResult(result) if result.ok => Ok(()),
        Message::ControlAttentionResolveResult(_) => Err(ClientError::Core {
            code: "refused".into(),
            message: "core refused the attention resolve".into(),
        }),
        _ => Err(ClientError::Protocol(
            "unexpected attention resolve reply".into(),
        )),
    }
}

fn refusal_error(code: ErrorCode) -> ClientError {
    let code = wire_code(code).to_owned();
    ClientError::Core {
        message: format!("request refused: {code}"),
        code,
    }
}

fn reset_backoff(uptime: Duration, successful_reply: bool) -> bool {
    uptime >= Duration::from_secs(30) || successful_reply
}

fn initial_id(
    result: Result<String, ClientError>,
    state: &watch::Sender<ConnState>,
) -> Result<String, ClientError> {
    if let Err(error) = &result {
        state.send_replace(ConnState::Offline {
            reason: error.to_string(),
        });
    }
    result
}

fn next_id() -> Result<String, ClientError> {
    let mut random = [0u8; 10];
    aws_lc_rs::rand::fill(&mut random)
        .map_err(|_| ClientError::Protocol("randomness unavailable".into()))?;
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let mut n =
        (u128::from(ms) << 80) | random.iter().fold(0u128, |v, b| (v << 8) | u128::from(*b));
    let mut id = [b'0'; 26];
    for c in id.iter_mut().rev() {
        *c = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ"[(n & 31) as usize];
        n >>= 5;
    }
    Ok(String::from_utf8_lossy(&id).into_owned())
}

enum Cancel { Ref(String), Turn(u64) }

struct ChatGuard {
    id: Option<String>,
    cancellations: mpsc::Sender<Cancel>,
}
impl Drop for ChatGuard {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            let _ = self.cancellations.try_send(Cancel::Ref(id));
        }
    }
}

#[derive(Debug)]
enum FileWork {
    Message(String, Message, mpsc::UnboundedSender<(String, Message)>),
    EvictIdle,
}

// One blocking worker owns the receiver across reconnects, preserving arrival order
// without sharing a potentially poisoned mutex between independently spawned jobs.
fn start_file_receiver(mut receiver: crate::received::Receiver) -> mpsc::Sender<FileWork> {
    let worker = start_file_worker(move |message| match message {
        Some(message) => Some(receiver.dispatch(message)),
        None => { receiver.evict_idle(); None }
    });
    let weak = worker.downgrade();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        interval.tick().await;
        loop {
            interval.tick().await;
            let Some(worker) = weak.upgrade() else { break };
            if worker.send(FileWork::EvictIdle).await.is_err() { break; }
        }
    });
    worker
}

fn start_file_worker(mut dispatch: impl FnMut(Option<Message>) -> Option<Message> + Send + 'static) -> mpsc::Sender<FileWork> {
    let (tx, mut rx) = mpsc::channel::<FileWork>(32);
    tokio::task::spawn_blocking(move || {
        while let Some(work) = rx.blocking_recv() {
            let (reference, message, replies) = match work {
                FileWork::Message(reference, message, replies) => (reference, message, replies),
                FileWork::EvictIdle => { let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| dispatch(None))); continue; }
            };
            let id = match &message {
                Message::FileOffer(m) => m.transfer_id.clone(),
                Message::FileChunk(m) => m.transfer_id.clone(),
                Message::FileDone(m) => m.transfer_id.clone(),
                Message::FileCancel(m) => m.transfer_id.clone(),
                _ => continue,
            };
            let reply = file_dispatch_catching(id, || dispatch(Some(message)).expect("file dispatch returned no reply"));
            let _ = replies.send((reference, reply));
        }
    });
    tx
}

fn file_dispatch_catching(id: String, dispatch: impl FnOnce() -> Message) -> Message {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(dispatch)).unwrap_or_else(|_| {
        Message::FileReject(nova_proto::FileReject { transfer_id: id, code: "Internal".into(), message: "file handler failed".into() })
    })
}

fn renewal_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs().min(i64::MAX as u64) as i64
}

fn build_dialers(creds: &nova_pair::BoundCredentials, alternative: Option<&str>) -> Result<Vec<Dialer>, ClientError> {
    let chain = creds.client_cert_chain.iter().cloned().map(Into::into).collect();
    let all: Vec<&[u8]> = creds.ca_certs.iter().map(Vec::as_slice).collect();
    let tls = Arc::new(nova_pki::client_config_with(
        &all, chain, &creds.key, None,
    ).map_err(|e| ClientError::Protocol(e.to_string()))?);
    let addresses = ordered_core_addresses(&creds.core_addrs, alternative)?;
    let dialers: Vec<_> = addresses.iter().filter_map(|addr| {
        let host = address_host(addr)?;
        Some(Dialer::new(addr, host, tls.clone(), nova_link::Config::new(&creds.node_id)))
    }).collect();
    if dialers.is_empty() { return Err(ClientError::Protocol("no valid core address".into())); }
    Ok(dialers)
}

async fn run(
    mut renewer: nova_pair::renewal::Renewer,
    mut dialers: Vec<Dialer>,
    mut dial_chain: Vec<Vec<u8>>,
    mut dial_addrs: Vec<String>,
    mut dial_ca: Vec<u8>,
    initial_cas: Vec<Vec<u8>>,
    key: Arc<nova_pki::PkiKey>,
    state_dir: std::path::PathBuf,
    alternative: Option<String>,
    hello: Hello,
    mut rx: mpsc::Receiver<Request>,
    mut cancel_rx: mpsc::Receiver<Cancel>,
    state: watch::Sender<ConnState>,
    receiver: mpsc::Sender<FileWork>,
    channels: (
        broadcast::Sender<AttentionChanged>,
        watch::Sender<nova_proto::ControlDesktopChanged>,
        watch::Sender<Vec<nova_proto::ScheduleTask>>,
        watch::Sender<Vec<nova_proto::EmailAccount>>,
        watch::Sender<Vec<nova_proto::McpServer>>,
        watch::Sender<SecretSnapshot>,
        Arc<OutgoingState>,
        broadcast::Sender<ChatPush>,
        broadcast::Sender<nova_proto::ControlTurnEvent>,
        broadcast::Sender<nova_proto::ControlConversationChanged>,
        broadcast::Sender<nova_proto::ControlSettingsChanged>,
        broadcast::Sender<nova_proto::ControlLocationChanged>,
        broadcast::Sender<nova_proto::ControlTimeZoneChanged>,
        broadcast::Sender<nova_proto::ControlVoiceDevicesResult>,
        broadcast::Sender<nova_proto::ControlStyleChanged>,
        broadcast::Sender<nova_proto::ControlQuietChanged>,
        broadcast::Sender<nova_proto::ControlBrainModel>,
        mpsc::Receiver<bool>,
        broadcast::Sender<VoiceEvent>,
        mpsc::Receiver<VoiceCmd>,
        watch::Sender<Option<u64>>,
    ),
) {
    let (attention, desktop, schedule, email, mcp, secrets, outgoing, chat_push, turns, conversation, settings, location, time_zone, voice_devices, style, quiet, brain_model, mut presence_rx, voice, mut voice_rx, voice_epoch) = channels;
    let mut dial_cas = initial_cas.into_iter().collect::<std::collections::BTreeSet<_>>();
    let mut epoch = 0u64;
    let mut attempt = 0u32;
    loop {
        if rx.is_closed() {
            return;
        }
        state.send_replace(ConnState::Connecting);
        let mut renewal_pending = None;
        let mut reason = String::new();
        match renewer.dial() {
            Ok(Some(selected)) => {
                let cas = selected.credentials.ca_certs.iter().cloned()
                    .collect::<std::collections::BTreeSet<_>>();
                if dialers.is_empty() || selected.credentials.client_cert_chain != dial_chain
                    || selected.credentials.core_addrs != dial_addrs || cas != dial_cas
                {
                    match build_dialers(&selected.credentials, alternative.as_deref()) {
                        Ok(rebuilt) => {
                            dialers = rebuilt;
                            dial_chain = selected.credentials.client_cert_chain.clone();
                            dial_addrs = selected.credentials.core_addrs.clone();
                            dial_ca = selected.credentials.ca_cert_der.clone();
                            dial_cas = cas;
                            renewal_pending = selected.pending;
                        }
                        Err(error) => {
                            eprintln!("renewal dialer rebuild failed: {error}");
                            if !dial_cas.is_subset(&cas) {
                                dialers.clear();
                                reason = "trusted CA configuration unavailable".into();
                            }
                        }
                    }
                } else { renewal_pending = selected.pending; }
            }
            Ok(None) => {},
            Err(error) => eprintln!("renewal credentials unavailable: {error}"),
        }
        let mut connected = None;
        let mut fallback = false;
        for dialer in &dialers {
            let result = dialer.connect(&hello, Some(1)).await;
            match result {
                Ok((session, ack)) if ack.accepted_minor >= 5 => {
                    if let Err(error) = renewer.accepted(renewal_pending.as_ref()) { eprintln!("renewal promotion failed: {error}"); }
                    connected = Some((session, ack.accepted_minor));
                    break;
                }
                Ok(_) => reason = "core does not support control v1".into(),
                Err(e) => {
                    if renewal_pending.is_some() && matches!(e, nova_link::LinkError::Refused(_) | nova_link::LinkError::NotEnrolled(_)) {
                        match renewer.refused(renewal_pending.as_ref()) {
                            Ok(true) => { fallback = true; break; }
                            Ok(false) => {},
                            Err(error) => eprintln!("renewal fallback failed: {error}"),
                        }
                    }
                    reason = e.to_string();
                },
            }
        }
        if fallback { continue; }
        if let Some((mut session, accepted_minor)) = connected {
            let connected_at = tokio::time::Instant::now();
            let mut successful_reply = false;
            let mut pending: HashMap<String, Reply> = HashMap::new();
            let mut voice_refs = VecDeque::new();
            let mut unmatched_errors = 0u64;
            // A late or malformed response must not echo a submitted value in diagnostics.
            let mut secret_sent = false;
            let mut unmatched_last_log: Option<tokio::time::Instant> = None;
            let mut speak_stream = None;
            // Replies must not block the worker while the request queue is full.
            let (file_reply_tx, mut file_reply_rx) = mpsc::unbounded_channel::<(String, Message)>();
            let sync_id = match initial_id(next_id(), &state) {
                Ok(id) => id,
                Err(_) => { renewer.disconnected(renewal_now()); return; },
            };
            let sync = Envelope::new(
                &sync_id,
                &hello.node_id,
                None,
                Message::ControlAttentionList(ControlAttentionList { all: Some(false) }),
            );
            let desktop_sync_id = match initial_id(next_id(), &state) { Ok(id) => id, Err(_) => { renewer.disconnected(renewal_now()); return; } };
            let desktop_sync = Envelope::new(&desktop_sync_id, &hello.node_id, None, Message::ControlDesktopList(nova_proto::ControlDesktopList {}));
            let schedule_sync_id = match initial_id(next_id(), &state) { Ok(id) => id, Err(_) => { renewer.disconnected(renewal_now()); return; } };
            let schedule_sync = Envelope::new(&schedule_sync_id, &hello.node_id, None, Message::ControlScheduleList(nova_proto::ControlScheduleList {}));
            let mut schedule_generation = 0u64;
            let mut schedule_lists = HashMap::from([(schedule_sync_id.clone(), schedule_generation)]);
            let email_sync_id = match initial_id(next_id(), &state) { Ok(id) => id, Err(_) => { renewer.disconnected(renewal_now()); return; } };
            let email_sync = Envelope::new(&email_sync_id, &hello.node_id, None, Message::ControlEmailAccounts(nova_proto::ControlEmailAccounts {}));
            let mut email_generation = 0u64;
            let mut email_lists = HashMap::from([(email_sync_id.clone(), email_generation)]);
            let mcp_sync_id = match initial_id(next_id(), &state) { Ok(id) => id, Err(_) => { renewer.disconnected(renewal_now()); return; } };
            let mcp_sync = Envelope::new(&mcp_sync_id, &hello.node_id, None, Message::ControlMcpList(nova_proto::ControlMcpList {}));
            let mut mcp_generation = 0u64;
            let mut mcp_lists = HashMap::from([(mcp_sync_id.clone(), mcp_generation)]);
            let supported = accepted_minor >= nova_proto::SECRETS_MINOR;
            let secret_sync_id = if supported { match initial_id(next_id(), &state) { Ok(id) => Some(id), Err(_) => { renewer.disconnected(renewal_now()); return; } } } else { None };
            let mut secret_generation = 0u64;
            let mut secret_lists = HashMap::new();
            if let Some(id) = &secret_sync_id { secret_lists.insert(id.clone(), secret_generation); }
            let secret_sync = secret_sync_id.as_ref().map(|id| Envelope::new(id, &hello.node_id, None, Message::ControlSecretList(nova_proto::ControlSecretList {})));
            if session.send(&sync).await.is_ok() && session.send(&desktop_sync).await.is_ok() && session.send(&schedule_sync).await.is_ok() && session.send(&email_sync).await.is_ok() && session.send(&mcp_sync).await.is_ok() && match &secret_sync { Some(sync) => session.send(sync).await.is_ok(), None => true } {
                if supported { secrets.send_modify(|snapshot| snapshot.supported = true); }
                else { secrets.send_replace(SecretSnapshot::default()); }
                let Some(next_epoch) = epoch.checked_add(1) else { renewer.disconnected(renewal_now()); return; };
                epoch = next_epoch;
                voice_epoch.send_replace(Some(epoch));
                state.send_replace(ConnState::Connected);
                let interval = session
                    .heartbeat_interval()
                    .unwrap_or(Duration::from_secs(15));
                let mut heartbeat =
                    tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
                let mut renewal_interval = tokio::time::interval(Duration::from_secs(3600));
                renewal_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                let mut renewal_id: Option<String> = None;
                let (trust_jobs, mut trust_job_rx) =
                    mpsc::channel::<(String, Vec<u8>, Vec<u8>)>(16);
                let (trust_results, mut trust_result_rx) = mpsc::channel(16);
                let trust_dir = state_dir.clone();
                let trust_bound = dial_ca.clone();
                let trust_key = key.clone();
                tokio::spawn(async move {
                    while let Some((id, ca, signature)) = trust_job_rx.recv().await {
                        let fingerprint = nova_pki::sha384_hex(&ca);
                        let dir = trust_dir.clone();
                        let bound = trust_bound.clone();
                        let key = trust_key.clone();
                        let result = tokio::task::spawn_blocking(move || {
                            nova_pair::accept_trust_offer(
                                &dir, &key, &bound, &ca, &signature, renewal_now(),
                            ).map(|_| ())
                        }).await.unwrap_or(Err(nova_pair::TrustError::Storage));
                        if trust_results.send((id, fingerprint, result)).await.is_err() { break; }
                    }
                });
                let mut desktop_refresh = None;
                let mut desktop_refresh_id: Option<String> = None;
                loop {
                    let occupied = { let snapshot = desktop.borrow(); !snapshot.pending.is_empty() || !snapshot.active.is_empty() || !snapshot.queue.is_empty() };
                    if occupied && desktop_refresh.is_none() {
                        desktop_refresh = Some(tokio::time::Instant::now() + Duration::from_secs(10));
                    } else if !occupied {
                        desktop_refresh = None;
                    }
                    tokio::select! {
                        biased;
                        Some((reference, fingerprint, result)) = trust_result_rx.recv() => {
                            let reason = match result {
                                Ok(()) => None,
                                Err(nova_pair::TrustError::Invalid) => {
                                    Some(nova_proto::TrustRefusal::Invalid)
                                }
                                Err(nova_pair::TrustError::Storage) => {
                                    Some(nova_proto::TrustRefusal::Storage)
                                }
                            };
                            let id = match next_id() { Ok(id) => id, Err(_) => break };
                            let reply = Envelope::new(id, &hello.node_id, Some(reference),
                                Message::TrustUpdateResult(nova_proto::TrustUpdateResult {
                                    fingerprint, ok: reason.is_none(), reason,
                                }));
                            if session.send(&reply).await.is_err() { break; }
                        },
                        Some((reference, message)) = file_reply_rx.recv() => {
                            let id = match next_id() { Ok(id) => id, Err(_) => break };
                            if session.send(&Envelope::new(id, &hello.node_id, Some(reference), message)).await.is_err() { break; }
                        },
                        Some(cancel) = cancel_rx.recv() => {
                            let message = match cancel {
                                Cancel::Ref(id) if matches!(pending.remove(&id), Some(Reply::Chat(_))) => {
                                    if accepted_minor < 6 { break; }
                                    Some(nova_proto::ControlTextCancel { r#ref: id, turn_id: None })
                                }
                                Cancel::Turn(turn_id) if accepted_minor >= 8 => Some(nova_proto::ControlTextCancel { r#ref: String::new(), turn_id: Some(turn_id) }),
                                _ => None,
                            };
                            if let Some(message) = message {
                                let cancel_id = match next_id() { Ok(id) => id, Err(_) => break };
                                let env = Envelope::new(cancel_id, &hello.node_id, None, Message::ControlTextCancel(message));
                                if session.send(&env).await.is_err() { break; }
                            }
                        },
                        Some(cmd) = voice_rx.recv() => {
                            let Some(cmd) = gate_voice_command(cmd, epoch, accepted_minor) else { continue; };
                            let VoiceCmd { kind, ack, .. } = cmd;
                            match kind {
                                VoiceCmdKind::Msg(message) => {
                                    let Some((command, stream_id, ack)) = prepare_voice_message(&message, ack) else { continue; };
                                    let id = match next_id() { Ok(id) => id, Err(e) => { let _ = ack.send(Err(e)); continue; } };
                                    let env = Envelope::new(&id, &hello.node_id, None, message);
                                    if voice_refs.len() == MAX_VOICE_REFS { voice_refs.pop_front(); }
                                    voice_refs.push_back((id, command, stream_id));
                                    let result = session.send(&env).await.map_err(|_| ClientError::Offline);
                                    let failed = result.is_err();
                                    let _ = ack.send(result);
                                    if failed { break; }
                                }
                                VoiceCmdKind::Frames(frames) => {
                                    let mut result = Ok(());
                                    for frame in frames { if session.send_frame(&frame).await.is_err() { result = Err(ClientError::Offline); break; } }
                                    let failed = result.is_err();
                                    let _ = ack.send(result);
                                    if failed { break; }
                                }
                            }
                        },
                        Some(active) = presence_rx.recv() => {
                            if let Some(message) = presence_message(accepted_minor, active) {
                                let id = match next_id() { Ok(id) => id, Err(_) => break };
                                let env = Envelope::new(id, &hello.node_id, None, message);
                                if session.send(&env).await.is_err() { break; }
                            }
                        },
                        req = rx.recv() => match req {
                            None => { renewer.disconnected(renewal_now()); return; },
                            Some(req) if req.reply.is_closed() => {},
                            Some(req) if nova_proto::skills_unsupported(&req.message, accepted_minor) => {
                                 req.reply.fail(ClientError::Core { code: "unsupported".into(), message: "skills require protocol minor 21".into() });
                             },
                             Some(req) if nova_proto::voice_targets_unsupported(&req.message, accepted_minor) => {
                                req.reply.fail(ClientError::Core { code: "unsupported".into(), message: "Actualiza Nova en el servidor para elegir varios dispositivos.".into() });
                            },
                            Some(req) if nova_proto::time_zone_unsupported(&req.message, accepted_minor) => {
                                req.reply.fail(ClientError::Core { code: "unsupported".into(), message: "time zone requires protocol minor 22".into() });
                            },
                            Some(req) if location_unsupported(&req.message, accepted_minor) => {
                                req.reply.fail(ClientError::Core { code: "unsupported".into(), message: "location requires protocol minor 18".into() });
                            },
                            Some(req) if quiet_unsupported(&req.message, accepted_minor) => {
                                req.reply.fail(ClientError::Core {
                                    code: "unsupported".into(),
                                    message: "quiet requires protocol minor 15".into(),
                                });
                            },
                            Some(req) if accepted_minor < nova_proto::SECRETS_MINOR && matches!(req.message, Message::ControlSecretList(_) | Message::ControlSecretUpsert(_) | Message::ControlSecretDelete(_)) => {
                                req.reply.fail(ClientError::SecretsUnsupported);
                            },
                            Some(req) if req.epoch.is_some_and(|request_epoch| request_epoch != epoch) => {
                                req.reply.fail(ClientError::Offline);
                            },
                            Some(req) if accepted_minor < VOICE_MINOR && matches!(req.message, Message::ControlListenStart(_)) => {
                                req.reply.fail(voice_unsupported());
                            },
                            Some(mut req) => {
                                if let Message::ControlAttentionAnswer(answer) = req.message {
                                    match answer_for_minor(answer.attention_id, answer.value, answer.values, answer.following, accepted_minor) {
                                        Ok(answer) => req.message = Message::ControlAttentionAnswer(answer),
                                        Err(error) => { req.reply.fail(error); continue; },
                                    }
                                }
                                let id = match req.id { Some(id) => id, None => match next_id() { Ok(id) => id, Err(e) => { req.reply.fail(e); continue; } } };
                                if matches!(req.message, Message::ControlScheduleList(_)) { schedule_lists.insert(id.clone(), schedule_generation); }
                                if matches!(req.message, Message::ControlEmailAccounts(_)) { email_lists.insert(id.clone(), email_generation); }
                                if matches!(req.message, Message::ControlMcpList(_)) { mcp_lists.insert(id.clone(), mcp_generation); }
                                if matches!(req.message, Message::ControlSecretList(_)) { secret_lists.insert(id.clone(), secret_generation); }
                                if matches!(req.message, Message::ControlSecretUpsert(_)) { secret_sent = true; }
                                let env = Envelope::new(&id, &hello.node_id, None, req.message);
                                pending.insert(id, req.reply);
                                if session.send(&env).await.is_err() { break; }
                            }
                        },
                        _ = async { tokio::time::sleep_until(desktop_refresh.unwrap()).await }, if desktop_refresh.is_some() => {
                            let id = match next_id() { Ok(id) => id, Err(_) => break };
                            let env = Envelope::new(&id, &hello.node_id, None, Message::ControlDesktopList(nova_proto::ControlDesktopList {}));
                            if session.send(&env).await.is_err() { break; }
                            desktop_refresh_id = Some(id);
                            desktop_refresh = Some(tokio::time::Instant::now() + Duration::from_secs(10));
                        },
                        _ = heartbeat.tick() => {
                            pending.retain(|_, reply| matches!(reply, Reply::Chat(_)) || !reply.is_closed());
                            schedule_lists.retain(|id, _| id == &schedule_sync_id || pending.contains_key(id));
                            email_lists.retain(|id, _| id == &email_sync_id || pending.contains_key(id));
                            mcp_lists.retain(|id, _| id == &mcp_sync_id || pending.contains_key(id));
                            secret_lists.retain(|id, _| Some(id) == secret_sync_id.as_ref() || pending.contains_key(id));
                            let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
                            if session.send_heartbeat(ts).await.is_err() { break; }
                        },
                        _ = renewal_interval.tick() => {
                            let now = renewal_now();
                            match renewer.poll(accepted_minor, now) {
                                Ok(Some(request)) => {
                                    let id = match next_id() { Ok(id) => id, Err(_) => break };
                                    let message = Envelope::new(&id, &hello.node_id, None, Message::CertRenew(nova_proto::CertRenew { csr: request.csr, nonce: request.nonce }));
                                    renewer.sent(&id, now);
                                    renewal_id = Some(id);
                                    if session.send(&message).await.is_err() { eprintln!("renewal send failed"); break; }
                                }
                                Ok(None) => {},
                                Err(error) => eprintln!("renewal poll failed: {error}"),
                            }
                        },
                        event = session.next() => match event {
                            Ok(Event::Message(env)) => {
                                if let Message::TrustUpdate(update) = &env.message {
                                    if accepted_minor >= nova_proto::TRUST_MINOR
                                        && env.node == hello.node_id
                                    {
                                        let ca = nova_pair::unhex(&update.next_ca)
                                            .unwrap_or_default();
                                        let signature = nova_pair::unhex(&update.signature)
                                            .unwrap_or_default();
                                        if let Err(error) = trust_jobs.try_send(
                                            (env.id, ca, signature),
                                        ) {
                                            let (reference, ca, _) = error.into_inner();
                                            let id = match next_id() {
                                                Ok(id) => id,
                                                Err(_) => break,
                                            };
                                            let result = nova_proto::TrustUpdateResult {
                                                fingerprint: nova_pki::sha384_hex(&ca),
                                                ok: false,
                                                reason: Some(nova_proto::TrustRefusal::Storage),
                                            };
                                            let reply = Envelope::new(
                                                id, &hello.node_id, Some(reference),
                                                Message::TrustUpdateResult(result),
                                            );
                                            if session.send(&reply).await.is_err() { break; }
                                        }
                                    }
                                    continue;
                                }
                                if matches!(env.message, Message::CertRenewResult(_)) || (matches!(env.message, Message::Error(_)) && renewal_id.as_deref().is_some_and(|id| env.r#ref.as_deref() == Some(id))) {
                                    if let Some(id) = env.r#ref.as_deref() {
                                        use nova_pair::renewal::{RetryReason, RenewalReply, RenewalOutcome};
                                        let mut reason = RetryReason::Unknown;
                                        let bundle = match &env.message {
                                            Message::CertRenewResult(result) => {
                                                if let Some(value) = &result.bundle { serde_json::from_str::<nova_pair::SignedBundle>(value).ok() }
                                                else {
                                                    reason = match result.reason.unwrap_or(nova_proto::CertRenewReason::Unknown) {
                                                        nova_proto::CertRenewReason::Unavailable => RetryReason::Unavailable,
                                                        nova_proto::CertRenewReason::RateLimited => RetryReason::RateLimited,
                                                        nova_proto::CertRenewReason::Revoked => RetryReason::Revoked,
                                                        nova_proto::CertRenewReason::KeyMismatch => RetryReason::KeyMismatch,
                                                        nova_proto::CertRenewReason::InvalidCsr => RetryReason::InvalidCsr,
                                                        nova_proto::CertRenewReason::Unknown => RetryReason::Unknown,
                                                    };
                                                    None
                                                }
                                            }
                                            Message::Error(error) => {
                                                if matches!(error.code, ErrorCode::Busy | ErrorCode::Internal) { reason = RetryReason::Unavailable; }
                                                None
                                            }
                                            _ => None,
                                        };
                                        let reply = match &bundle { Some(bundle) => RenewalReply::Bundle(bundle), None => RenewalReply::Refused(reason) };
                                        match renewer.reply(id, reply, renewal_now()) {
                                            RenewalOutcome::Ignored => {},
                                            RenewalOutcome::Stored => eprintln!("renewal stored"),
                                            RenewalOutcome::Failed => eprintln!("renewal failed: {reason:?}"),
                                            RenewalOutcome::InvalidBundle(_) => eprintln!("renewal failed: invalid bundle"),
                                        }
                                    }
                                    continue;
                                }
                                let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis().min(u128::from(u64::MAX)) as u64;
                                if env.r#ref.is_none() && matches!(env.message, Message::FileOffer(_) | Message::FileChunk(_) | Message::FileDone(_) | Message::FileCancel(_)) {
                                    if receiver.send(FileWork::Message(env.id, env.message, file_reply_tx.clone())).await.is_err() { break; }
                                    continue;
                                }
                                if let Message::FileStatus(status) = &env.message {
                                    if env.r#ref.is_none() && env.refusal().is_none() {
                                        outgoing.update(|items| {
                                            if let Some(item) = items.iter_mut().find(|item| item.status.transfer_id == status.transfer_id) {
                                                if item.status == *status { return false; }
                                                item.status = status.clone();
                                            } else { items.push(OutgoingFile { status:status.clone(), name:None, to:None }); }
                                            true
                                        });
                                    }
                                    if env.r#ref.is_none() { continue; }
                                }
                                if let Message::ControlSecretChanged(change) = &env.message {
                                    if supported && env.r#ref.is_none() && env.refusal().is_none() {
                                        secret_generation = secret_generation.wrapping_add(1);
                                        secrets.send_replace(SecretSnapshot { supported: true, secrets: change.secrets.clone() });
                                    }
                                    continue;
                                }
                                if let Some(id) = env.r#ref.as_ref() {
                                    if let Some(generation) = secret_lists.remove(id) {
                                        if generation == secret_generation && env.refusal().is_none() {
                                            if let Message::ControlSecretResult(result) = &env.message {
                                                if result.ok { if let Some(items) = &result.secrets {
                                                    secret_generation = secret_generation.wrapping_add(1);
                                                    secrets.send_replace(SecretSnapshot { supported: true, secrets: items.clone() });
                                                } }
                                            }
                                        }
                                        if Some(id) == secret_sync_id.as_ref() { continue; }
                                    }
                                }
                                if let Message::ControlMcpChanged(change) = &env.message {
                                    if env.r#ref.is_none() && env.refusal().is_none() {
                                        mcp_generation = mcp_generation.wrapping_add(1);
                                        mcp.send_replace(change.servers.clone());
                                    }
                                    continue;
                                }
                                if let Some(id) = env.r#ref.as_ref() {
                                    if let Some(generation) = mcp_lists.remove(id) {
                                        if generation == mcp_generation && env.refusal().is_none() {
                                            if let Message::ControlMcpResult(result) = &env.message {
                                                if result.ok { if let Some(servers) = &result.servers {
                                                    mcp_generation = mcp_generation.wrapping_add(1);
                                                    mcp.send_replace(servers.clone());
                                                } }
                                            }
                                        }
                                        if id == &mcp_sync_id { continue; }
                                    }
                                }
                                if let Message::ControlEmailChanged(change) = &env.message {
                                    if env.r#ref.is_none() && env.refusal().is_none() {
                                        email_generation = email_generation.wrapping_add(1);
                                        email.send_replace(change.accounts.clone());
                                    }
                                    continue;
                                }
                                if let Some(id) = env.r#ref.as_ref() {
                                    if let Some(generation) = email_lists.remove(id) {
                                        if generation == email_generation && env.refusal().is_none() {
                                            if let Message::ControlEmailResult(result) = &env.message {
                                                if result.ok { if let Some(accounts) = &result.accounts {
                                                    email_generation = email_generation.wrapping_add(1);
                                                    email.send_replace(accounts.clone());
                                                } }
                                            }
                                        }
                                        if id == &email_sync_id { continue; }
                                    }
                                }
                                if let Message::ControlScheduleChanged(change) = &env.message {
                                    if env.r#ref.is_none() && env.refusal().is_none() {
                                        schedule_generation = schedule_generation.wrapping_add(1);
                                        schedule.send_replace(change.tasks.clone());
                                    }
                                    continue;
                                }
                                if let Some(id) = env.r#ref.as_ref() {
                                    if let Some(generation) = schedule_lists.remove(id) {
                                        if generation == schedule_generation && env.refusal().is_none() {
                                            if let Message::ControlScheduleResult(result) = &env.message {
                                                if result.ok { if let Some(tasks) = &result.tasks {
                                                    schedule_generation = schedule_generation.wrapping_add(1);
                                                    schedule.send_replace(tasks.clone());
                                                } }
                                            }
                                        }
                                        if id == &schedule_sync_id { continue; }
                                    }
                                }
                                if matches!(env.message, Message::ControlDesktopChanged(_)) && env.r#ref.as_ref().is_some_and(|id| id != &desktop_sync_id && Some(id) != desktop_refresh_id.as_ref() && !pending.contains_key(id)) { continue; }
                                if env.r#ref.as_ref().is_some_and(|id| Some(id) == desktop_refresh_id.as_ref()) { desktop_refresh_id = None; }
                                if route_desktop(&env, &desktop, now_ms) { continue; }
                                if route_voice(&env, &voice, &mut speak_stream, &mut voice_refs) { continue; }
                                if route_settings(&env, &settings) { continue; }
                                if route_location(&env, &location) { continue; }
                                if route_time_zone(&env, &time_zone) { continue; }
                                if route_voice_devices(&env, &voice_devices) { continue; }
                                if route_style(&env, &style) { continue; }
                                if route_quiet(&env, &quiet) { continue; }
                                if route_brain_model(&env, &brain_model) { continue; }
                                if let Message::ControlConversationChanged(change) = &env.message {
                                    if env.r#ref.is_none() && env.refusal().is_none() { let _ = conversation.send(change.clone()); }
                                    continue;
                                }
                                if matches!(&env.message, Message::ControlTurnEvent(_)) { route_turn_event(&env, &mut pending, &turns); continue; }
                                if route_chat_push(&env.message, &chat_push) { continue; }
                                if env.r#ref.is_none() && matches!(&env.message, Message::Unknown(_)) {
                                    if secret_sent { eprintln!("ignoring unknown push"); }
                                    else { eprintln!("ignoring unknown push: {:?}", env.message); }
                                    continue;
                                }
                                if let Some(code) = env.refusal() { if let Some(reply) = env.r#ref.as_ref().and_then(|id| pending.remove(id)) { reply.fail(refusal_error(code)); } continue; }
                                if env.r#ref.is_some() && !matches!(&env.message, Message::Error(_) | Message::ControlTextReply(nova_proto::ControlTextReply { kind: nova_proto::ControlTextReplyKind::Error, .. }) | Message::ControlAttentionResolveResult(nova_proto::SessionCloseResult { ok: false })) {
                                    successful_reply |= env.r#ref.as_deref() == Some(sync_id.as_str()) && matches!(&env.message, Message::ControlAttentionListResult(_))
                                        || env.r#ref.as_ref().is_some_and(|id| pending.contains_key(id));
                                }
                                if let Message::ControlAttentionChanged(change) = &env.message { let _ = attention.send(change.clone()); continue; }
                                if env.r#ref.as_deref() == Some(sync_id.as_str()) {
                                    if let Message::ControlAttentionListResult(list) = env.message { let _ = attention.send(AttentionChanged { counts: list.counts, item: None, resolved_ids: Vec::new() }); }
                                    continue;
                                }
                                if let Some(id) = env.r#ref.as_ref() {
                                    if let Some(reply) = pending.remove(id) {
                                        match (reply, env.message) {
                                            (Reply::Single(tx), message) => { let result = match message { Message::Error(e) => Err(ClientError::Core { code: wire_code(e.code).into(), message: e.message }), other => Ok(other) }; let _ = tx.send(result); }
                                            (Reply::Chat(tx), Message::ControlTextReply(reply)) => {
                                                use nova_proto::ControlTextReplyKind::*;
                                                let (event, terminal) = match reply.kind { Tool => (ChatEvent::Tool { name: reply.tool.unwrap_or_default() }, false), Delta => (ChatEvent::Delta { text: reply.text.unwrap_or_default() }, false), Final => (ChatEvent::Final { text: reply.text.unwrap_or_default(), aborted: reply.aborted.unwrap_or(false) }, true), Error => (ChatEvent::Error { code: reply.code.unwrap_or_else(|| "protocol".into()), message: reply.message.unwrap_or_default() }, true) };
                                                let _ = tx.send(ChatReply { turn_id: reply.turn_id, event });
                                                if !terminal { pending.insert(id.clone(), Reply::Chat(tx)); }
                                            }
                                            (Reply::Chat(tx), Message::Error(e)) => { let (code, message) = error_parts(ClientError::Core { code: wire_code(e.code).into(), message: e.message }); let _ = tx.send(ChatReply { turn_id: None, event: ChatEvent::Error { code, message } }); }
                                            (Reply::Chat(tx), _) => { let _ = tx.send(ChatReply { turn_id: None, event: ChatEvent::Error { code: "protocol".into(), message: "unexpected chat response".into() } }); }
                                        }
                                    } else if let Message::Error(error) = &env.message {
                                        unmatched_errors = unmatched_errors.saturating_add(1);
                                        let now = tokio::time::Instant::now();
                                        if unmatched_last_log.is_none_or(|last| now.duration_since(last) >= Duration::from_secs(10)) {
                                            let message: String = if secret_sent { "redacted".into() } else { error.message.chars().take(200).flat_map(char::escape_default).collect() };
                                            eprintln!("unmatched core error: {}: {} (count={unmatched_errors})", wire_code(error.code), message);
                                            unmatched_last_log = Some(now);
                                        }
                                    }
                                }
                            },
                            Ok(Event::Frame(f)) => route_voice_frame(&f, &voice, speak_stream),
                            Ok(Event::Offline) | Err(_) => break,
                            _ => {}
                        }
                    }
                }
            }
            renewer.disconnected(renewal_now());
            voice_epoch.send_replace(None);
            if reset_backoff(connected_at.elapsed(), successful_reply) {
                attempt = 0;
            }
            state.send_replace(ConnState::Offline {
                reason: "connection lost".into(),
            });
            for (_, reply) in pending {
                reply.fail(ClientError::Offline);
            }
            reason = "connection lost".into();
        }
        state.send_replace(ConnState::Offline { reason });
        while presence_rx.try_recv().is_ok() {}
        while let Ok(cmd) = voice_rx.try_recv() { cmd.fail(ClientError::Offline); }
        while let Ok(req) = rx.try_recv() {
            req.reply.fail(ClientError::Offline);
        }
        let delay = Backoff::default().delay(attempt);
        attempt = attempt.saturating_add(1);
        tokio::time::sleep(delay).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_config_preserves_defaults_and_accepts_override() {
        let default = ClientConfig::default().device_info();
        assert_eq!(default.os, std::env::consts::OS);
        assert_eq!(default.user, std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME")).unwrap_or_default());
        let configured = ClientConfig {
            device: Some(DeviceInfo { os: "ios".into(), user: "browser".into() }),
            ..Default::default()
        }.device_info();
        assert_eq!(configured.os, "ios");
        assert_eq!(configured.user, "browser");
    }

    #[tokio::test]
    async fn secret_commands_are_gated_on_minor_twelve() {
        use nova_link::{Acceptor, CertStatus, Config, HelloPolicy};
        use nova_pair::{connect, hex, Bundle};
        use nova_pki::{Ca, PkiKey};
        use tokio::net::TcpListener;
        tokio::time::timeout(Duration::from_secs(20), async {
            let tmp = tempfile::tempdir().unwrap();
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
            let ca = Ca::generate(now).unwrap();
            let key = PkiKey::generate().unwrap();
            let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
            let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
            let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let path = tmp.path().to_owned();
            let (tx, rx) = oneshot::channel();
            let pairing = tokio::spawn(async move { crate::pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap() });
            let announcement = rx.await.unwrap();
            let mut contact = connect(&announcement.endpoint, None).await.unwrap();
            let csr = contact.fetch_csr().await.unwrap();
            let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
            let bundle = Bundle { node_id: "control".into(), role: "control".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![addr.to_string()], ca_cert: hex(ca.cert_der()), client_cert: hex(&cert.der) };
            contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
            pairing.await.unwrap();
            let client = ControlClient::connect_with_minor(tmp.path(), ClientConfig::default(), 12).await.unwrap();
            let (tcp, _) = listener.accept().await.unwrap();
            let mut session = acceptor.accept(tcp).await.unwrap();
            session.serve_hello(&HelloPolicy::default()).await.unwrap();
            for _ in 0..5 { assert!(matches!(session.next().await.unwrap(), Event::Message(_))); }
            let mut state = client.connection_state();
            while !matches!(*state.borrow_and_update(), ConnState::Connected) { state.changed().await.unwrap(); }
            assert_eq!(client.secrets_snapshot(), SecretSnapshot::default());
            for result in [client.secret_list().await, client.secret_upsert(true, "TOKEN".into(), Some("fake-value".into()), vec![]).await, client.secret_delete("TOKEN").await] {
                let error = result.unwrap_err();
                assert_eq!(error.to_string(), "Actualiza core para usar los secretos");
                assert!(!format!("{error:?}").contains("fake-value"));
            }
            let (result, ()) = tokio::join!(client.mcp_list(), async {
                let Event::Message(request) = session.next().await.unwrap() else { panic!("expected MCP list") };
                assert!(matches!(request.message, Message::ControlMcpList(_)));
                session.send(&Envelope::new("result", "core", Some(request.id), Message::ControlMcpResult(nova_proto::ControlMcpResult { ok: true, servers: Some(vec![]), server: None, tools: None, error: None }))).await.unwrap();
            });
            assert!(result.unwrap().ok);
            assert!(matches!(*state.borrow(), ConnState::Connected));
            assert!(tokio::time::timeout(Duration::from_millis(200), session.next()).await.is_err());
        }).await.unwrap();
    }

    #[tokio::test]
    async fn file_worker_recovers_after_handler_panic() {
        let mut calls = 0;
        let worker = start_file_worker(move |message| {
            calls += 1;
            if calls == 1 { panic!("handler panic"); }
            message
        });
        let (replies, mut rx) = mpsc::unbounded_channel();
        for id in ["first", "second"] {
            let message = Message::FileDone(nova_proto::FileDone { transfer_id: id.into() });
            worker.send(FileWork::Message(id.into(), message, replies.clone())).await.unwrap();
        }
        let (reference, reply) = rx.recv().await.unwrap();
        assert_eq!(reference, "first");
        assert!(matches!(reply, Message::FileReject(r) if r.transfer_id == "first" && r.code == "Internal" && r.message == "file handler failed"));
        let (reference, reply) = rx.recv().await.unwrap();
        assert_eq!(reference, "second");
        assert!(matches!(reply, Message::FileDone(done) if done.transfer_id == "second"));
    }

    #[tokio::test]
    async fn desktop_pushes_keep_snapshot_and_ignore_invalid_or_correlated_requests() {
        let (tx, mut rx) = watch::channel(nova_proto::ControlDesktopChanged { pending: vec![], active: vec![], queue: vec![] });
        let request = nova_proto::ControlDesktopRequest { request_id: 7, node: "n".into(), controller: "Nova".into() };
        let push = Envelope::new("push", "core", None, Message::ControlDesktopRequest(request.clone()));
        assert!(route_desktop(&push, &tx, 1000));
        rx.changed().await.unwrap();
        assert_eq!(rx.borrow().pending[0], nova_proto::ControlDesktopPending { request_id: 7, node: "n".into(), controller: "Nova".into(), expires_ms: 121000 });
        assert!(route_desktop(&push, &tx, 2000));
        assert_eq!(rx.borrow().pending.len(), 1);
        assert_eq!(rx.borrow().pending[0].expires_ms, 121000);
        let snapshot = nova_proto::ControlDesktopChanged { pending: vec![], active: vec![nova_proto::ControlDesktopActive { node: "n".into(), controller: "Nova".into(), since_ms: 3, idle_expires_ms: 9 }], queue: vec![] };
        assert!(route_desktop(&Envelope::new("change", "core", None, Message::ControlDesktopChanged(snapshot.clone())), &tx, 2000));
        assert_eq!(*rx.borrow(), snapshot);
        assert!(route_desktop(&Envelope::new("bad", "core", Some("ref".into()), Message::ControlDesktopRequest(request)), &tx, 2000));
        assert_eq!(*rx.borrow(), snapshot);
    }

    #[tokio::test]
    async fn desktop_commands_send_wire_payloads_and_propagate_errors() {
        let (client, mut requests, _) = chat_test_client();
        let server = async {
            for expected in [
                Message::ControlDesktopAnswer(nova_proto::ControlDesktopAnswer { request_id: 7, accept: true }),
                Message::ControlDesktopAnswer(nova_proto::ControlDesktopAnswer { request_id: 7, accept: false }),
                Message::ControlDesktopStop(nova_proto::ControlDesktopStop { node: Some("n".into()) }),
                Message::ControlDesktopStop(nova_proto::ControlDesktopStop { node: None }),
                Message::ControlDesktopDequeue(nova_proto::ControlDesktopDequeue { queue_id: 17 }),
            ] {
                let request = requests.recv().await.unwrap();
                assert_eq!(request.message, expected);
                let Reply::Single(tx) = request.reply else { panic!("expected reply") };
                tx.send(Ok(Message::ControlDesktopChanged(nova_proto::ControlDesktopChanged { pending: vec![], active: vec![], queue: vec![] }))).unwrap();
            }
            let request = requests.recv().await.unwrap();
            let Reply::Single(tx) = request.reply else { panic!("expected reply") };
            tx.send(Err(ClientError::Core { code: "denied".into(), message: "denied".into() })).unwrap();
        };
        let calls = async {
            client.desktop_answer(7, true).await.unwrap();
            client.desktop_answer(7, false).await.unwrap();
            client.desktop_stop(Some("n".into())).await.unwrap();
            client.desktop_stop(None).await.unwrap();
            client.desktop_dequeue(17).await.unwrap();
            assert!(matches!(client.desktop_answer(7, true).await, Err(ClientError::Core { code, .. }) if code == "denied"));
            assert!(client.desktop_answer(0, true).await.is_err());
            assert!(client.desktop_stop(Some(String::new())).await.is_err());
        };
        tokio::join!(server, calls);
    }

    #[tokio::test(start_paused = true)]
    async fn voice_enqueue_unblocks_on_disconnect_when_queue_is_full() {
        let (mut client, _requests, _cancellations) = chat_test_client();
        let (tx, mut rx) = mpsc::channel(1);
        let (epoch, epoch_rx) = watch::channel(Some(1));
        client.voice_cmds = tx;
        client.voice_epoch = epoch_rx;
        let (ack, _result) = oneshot::channel();
        assert!(client.voice_cmds.try_send(VoiceCmd { epoch: 1, kind: VoiceCmdKind::Msg(Message::ControlVoiceSet(nova_proto::ControlVoiceSet { speak: false })), ack }).is_ok());
        let task = tokio::spawn(async move { client.set_voice(true).await });
        tokio::task::yield_now().await;
        epoch.send_replace(None);
        assert_eq!(task.await.unwrap(), Err(ClientError::Offline));
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn connected_slow_voice_write_does_not_time_out() {
        let (mut client, _requests, _cancellations) = chat_test_client();
        let (tx, mut rx) = mpsc::channel(1);
        let (_epoch, epoch_rx) = watch::channel(Some(1));
        client.voice_cmds = tx;
        client.voice_epoch = epoch_rx;
        let mut task = tokio::spawn(async move { client.set_voice(true).await });
        let command = rx.recv().await.unwrap();
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(tokio::time::timeout(Duration::from_millis(10), &mut task).await.is_err(), "healthy write timed out");
        command.ack.send(Ok(())).unwrap();
        assert_eq!(task.await.unwrap(), Ok(()));
    }

    #[tokio::test(start_paused = true)]
    async fn voice_ack_disconnect_drops_expired_command() {
        let (mut client, _requests, _cancellations) = chat_test_client();
        let (tx, mut rx) = mpsc::channel(1);
        let (epoch, epoch_rx) = watch::channel(Some(1));
        client.voice_cmds = tx;
        client.voice_epoch = epoch_rx;
        let task = tokio::spawn(async move { client.set_voice(true).await });
        let command = rx.recv().await.unwrap();
        epoch.send_replace(None);
        assert_eq!(tokio::time::timeout(Duration::from_millis(10), task).await.expect("disconnect must unblock ack wait").unwrap(), Err(ClientError::Offline));
        assert!(gate_voice_command(command, 1, VOICE_MINOR).is_none(), "expired command must not be sent later");
    }

    #[tokio::test]
    async fn voice_queue_rejects_stale_epoch_and_minor_eight() {
        let (mut client, _requests, _cancellations) = chat_test_client();
        let (tx, mut rx) = mpsc::channel(2);
        let (epoch_tx, epoch_rx) = watch::channel(Some(1));
        client.voice_cmds = tx;
        client.voice_epoch = epoch_rx;
        let (result, ()) = tokio::join!(client.set_voice(true), async {
            let cmd = rx.recv().await.unwrap();
            epoch_tx.send_replace(None);
            epoch_tx.send_replace(Some(2));
            assert!(gate_voice_command(cmd, 2, VOICE_MINOR).is_none());
        });
        assert_eq!(result, Err(ClientError::Offline));
        let (result, ()) = tokio::join!(client.speak_done(7), async {
            let cmd = rx.recv().await.unwrap();
            assert!(gate_voice_command(cmd, 2, VOICE_MINOR - 1).is_none());
        });
        assert_eq!(result, Err(voice_unsupported()));
        epoch_tx.send_replace(None);
        assert_eq!(client.listen_cancel(7).await, Err(ClientError::Offline));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn accepted_turn_reaches_chat_before_reply() {
        use futures_util::StreamExt;
        let (requests, mut rx) = mpsc::channel::<Request>(4);
        let (cancellations, _) = mpsc::channel(1);
        let (_, state) = watch::channel(ConnState::Connected);
        let (attention, _) = broadcast::channel(1);
        let (chat_push, _) = broadcast::channel(1);
        let (presence, _) = mpsc::channel(1);
        let (turns, mut events) = broadcast::channel(4);
        let client = ControlClient { device_id: "control".into(), uploads: tokio::sync::Mutex::new(HashMap::new()), requests, cancellations, state, attention, desktop: watch::channel(nova_proto::ControlDesktopChanged { pending: vec![], active: vec![], queue: vec![] }).1, schedule: watch::channel(vec![]).1, email: watch::channel(vec![]).1, mcp: watch::channel(vec![]).1, secrets: watch::channel(SecretSnapshot::default()).1, outgoing: OutgoingState::new(), received_files: watch::channel(vec![]).1, chat_push, turns: turns.clone(), conversation: broadcast::channel(1).0, settings: broadcast::channel(1).0, location: broadcast::channel(1).0, time_zone: broadcast::channel(1).0, voice_devices: broadcast::channel(1).0, style: broadcast::channel(1).0, quiet: broadcast::channel(1).0, brain_model: broadcast::channel(1).0, presence, voice: broadcast::channel(1).0, voice_cmds: mpsc::channel(1).0, voice_epoch: watch::channel(Some(1)).1 };
        let mut stream = client.ask_with_turns("hello", None).await;
        let request = rx.recv().await.unwrap();
        let id = request.id.unwrap();
        let mut pending = HashMap::from([(id.clone(), request.reply)]);
        let event: nova_proto::ControlTurnEvent = serde_json::from_value(serde_json::json!({"turn_id":42,"origin":"control","kind":"user","text":"hello"})).unwrap();
        route_turn_event(&Envelope::new("turn-42", "core", Some(id), Message::ControlTurnEvent(event.clone())), &mut pending, &turns);
        let reply = tokio::time::timeout(Duration::from_secs(1), stream.next()).await.unwrap().unwrap();
        assert_eq!(reply.turn_id, Some(42));
        assert_eq!(reply.event, ChatEvent::Delta { text: String::new() });
        assert_eq!(events.recv().await.unwrap(), event);
        assert_eq!(pending.len(), 1);
    }

    fn chat_test_client() -> (ControlClient, mpsc::Receiver<Request>, mpsc::Receiver<Cancel>) {
        let (requests, rx) = mpsc::channel(4);
        let (cancellations, cancel_rx) = mpsc::channel(4);
        let (_, state) = watch::channel(ConnState::Connected);
        let client = ControlClient {
            device_id: "control".into(), uploads: tokio::sync::Mutex::new(HashMap::new()),
            requests, cancellations, state,
            attention: broadcast::channel(1).0,
            desktop: watch::channel(nova_proto::ControlDesktopChanged { pending: vec![], active: vec![], queue: vec![] }).1,
            schedule: watch::channel(vec![]).1,
            email: watch::channel(vec![]).1,
            mcp: watch::channel(vec![]).1,
            secrets: watch::channel(SecretSnapshot::default()).1,
            outgoing: OutgoingState::new(),
            received_files: watch::channel(vec![]).1,
            chat_push: broadcast::channel(1).0,
            turns: broadcast::channel(1).0,
            conversation: broadcast::channel(1).0,
            settings: broadcast::channel(1).0, location: broadcast::channel(1).0, time_zone: broadcast::channel(1).0, voice_devices: broadcast::channel(1).0, style: broadcast::channel(1).0, quiet: broadcast::channel(1).0, brain_model: broadcast::channel(1).0,
            presence: mpsc::channel(1).0,
            voice: broadcast::channel(1).0,
            voice_cmds: mpsc::channel(1).0,
            voice_epoch: watch::channel(Some(1)).1,
        };
        (client, rx, cancel_rx)
    }

    #[tokio::test]
    async fn chat_transmits_attachments_and_legacy_chat_stays_empty() {
        let (client, mut requests, _) = chat_test_client();
        let _stream = client.ask_with_attachments("hola", None, vec!["file-1".into(), "file-2".into()]).await;
        let request = requests.recv().await.unwrap();
        let Message::ControlTextInput(input) = request.message else { panic!("expected text input") };
        assert_eq!(input.text, "hola");
        assert_eq!(input.attachments, vec!["file-1", "file-2"]);
        let _legacy = client.ask_with_turns("antes", None).await;
        let request = requests.recv().await.unwrap();
        let Message::ControlTextInput(input) = request.message else { panic!("expected text input") };
        assert!(input.attachments.is_empty());
    }

    #[tokio::test]
    async fn ask_hides_acceptance_and_keeps_legacy_replies() {
        use futures_util::StreamExt;
        let (client, mut requests, _) = chat_test_client();
        let mut stream = client.ask("hello", None).await;
        let request = requests.recv().await.unwrap();
        let Reply::Chat(tx) = request.reply else { panic!("expected chat") };
        tx.send(ChatReply { turn_id: Some(42), event: ChatEvent::Delta { text: String::new() } }).unwrap();
        let delta = ChatEvent::Delta { text: "hello".into() };
        tx.send(ChatReply { turn_id: None, event: delta.clone() }).unwrap();
        let final_event = ChatEvent::Final { text: "hello".into(), aborted: false };
        tx.send(ChatReply { turn_id: None, event: final_event.clone() }).unwrap();
        assert_eq!(stream.next().await, Some(delta));
        assert_eq!(stream.next().await, Some(final_event));
        assert_eq!(stream.next().await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn accepted_chat_waits_for_queued_execution() {
        use futures_util::{FutureExt, StreamExt};
        let (client, mut requests, mut cancellations) = chat_test_client();
        let mut stream = client.ask_with_turns("hello", None).await;
        let request = requests.recv().await.unwrap();
        let Reply::Chat(tx) = request.reply else { panic!("expected chat") };
        let marker = ChatReply { turn_id: Some(42), event: ChatEvent::Delta { text: String::new() } };
        tx.send(marker.clone()).unwrap();
        assert_eq!(stream.next().await, Some(marker));
        tokio::time::advance(Duration::from_secs(316)).await;
        assert!(stream.next().now_or_never().is_none());
        assert!(cancellations.try_recv().is_err());
        let final_reply = ChatReply { turn_id: Some(42), event: ChatEvent::Final { text: "hello".into(), aborted: false } };
        tx.send(final_reply.clone()).unwrap();
        assert_eq!(stream.next().await, Some(final_reply));
        assert_eq!(stream.next().await, None);
        drop(stream);
        assert!(cancellations.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn chat_without_acceptance_times_out() {
        use futures_util::StreamExt;
        let (client, mut requests, mut cancellations) = chat_test_client();
        let mut stream = client.ask_with_turns("hello", None).await;
        let request = requests.recv().await.unwrap();
        tokio::time::advance(Duration::from_secs(315)).await;
        assert_eq!(stream.next().await, Some(ChatReply { turn_id: None, event: ChatEvent::Error { code: "timeout".into(), message: "request timed out".into() } }));
        drop(stream);
        assert!(matches!(cancellations.try_recv(), Ok(Cancel::Ref(id)) if Some(&id) == request.id.as_ref()));
    }

    #[tokio::test(start_paused = true)]
    async fn executing_chat_timeout_carries_turn_id() {
        use futures_util::{FutureExt, StreamExt};
        let (client, mut requests, mut cancellations) = chat_test_client();
        let mut stream = client.ask_with_turns("hello", Some(10)).await;
        let request = requests.recv().await.unwrap();
        let Reply::Chat(tx) = request.reply else { panic!("expected chat") };
        let marker = ChatReply { turn_id: Some(42), event: ChatEvent::Delta { text: String::new() } };
        tx.send(marker.clone()).unwrap();
        assert_eq!(stream.next().await, Some(marker));
        tokio::time::advance(Duration::from_secs(30)).await;
        let delta = ChatReply { turn_id: Some(42), event: ChatEvent::Delta { text: "hi".into() } };
        tx.send(delta.clone()).unwrap();
        assert_eq!(stream.next().await, Some(delta));
        tokio::time::advance(Duration::from_secs(24)).await;
        assert!(stream.next().now_or_never().is_none());
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(stream.next().await, Some(ChatReply { turn_id: Some(42), event: ChatEvent::Error { code: "timeout".into(), message: "request timed out".into() } }));
        drop(stream);
        assert!(matches!(cancellations.try_recv(), Ok(Cancel::Ref(_))));
    }

    #[tokio::test]
    async fn brain_model_changed_routes_valid_unsolicited_events() {
        let (tx, mut rx) = broadcast::channel(4);
        let selection = nova_proto::ControlBrainModel { provider: "p".into(), model: "m".into(), level: "high".into() };
        let event = Envelope::new("event", "core", None, Message::ControlBrainModelChanged(selection.clone()));
        assert!(route_brain_model(&event, &tx));
        assert_eq!(rx.recv().await.unwrap(), selection);
        let invalid = Envelope::new("event", "core", Some("ref".into()), Message::ControlBrainModelChanged(selection));
        assert!(route_brain_model(&invalid, &tx));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn brain_model_requests_round_trip() {
        let (client, mut requests, _) = chat_test_client();
        let options = nova_proto::ControlBrainOptionsResult { models: vec![], current: None, selected: None, levels: vec![], fallback: None };
        let selection = nova_proto::ControlBrainModel { provider: "p".into(), model: "m".into(), level: "high".into() };
        let applied = nova_proto::ControlBrainModel { provider: "p".into(), model: "actual".into(), level: "low".into() };
        let server = async {
            let request = requests.recv().await.unwrap();
            assert!(matches!(request.message, Message::ControlBrainOptionsGet(_)));
            let Reply::Single(tx) = request.reply else { panic!() };
            tx.send(Ok(Message::ControlBrainOptionsResult(options.clone()))).unwrap();
            let request = requests.recv().await.unwrap();
            assert_eq!(request.message, Message::ControlBrainModelSet(selection.clone()));
            let Reply::Single(tx) = request.reply else { panic!() };
            tx.send(Ok(Message::ControlBrainModelResult(applied.clone()))).unwrap();
        };
        let calls = async {
            assert_eq!(client.brain_options_get().await.unwrap(), options);
            assert_eq!(client.brain_model_set("p", "m", "high").await.unwrap(), applied);
            assert!(client.brain_model_set("", "m", "high").await.is_err());
        };
        tokio::join!(server, calls);
    }

    #[tokio::test]
    async fn quiet_requests_and_push_routing() {
        use nova_proto::*;
        let (client, mut requests, _) = chat_test_client();
        let snapshot = QuietSnapshot {
            version: 1,
            tz: "Europe/Madrid".into(),
            tz_posix: None,
            schedules: vec![],
            manual: vec![],
            skips: vec![],
            state: QuietState {
                active: false,
                source: QuietSource::None,
                schedule_name: None,
                until_ms: None,
            },
            revision: 1,
        };
        let schedule = QuietScheduleWire {
            id: "stable".into(),
            name: "Noche".into(),
            days: vec![1, 3],
            start: "00:00".into(),
            end: "07:30".into(),
            devices: vec![QuietTarget::Kind(QuietKind::Phone)],
            enabled: true,
        };
        let targets = vec![QuietTarget::Device("phone".into())];
        let mut changes = client.subscribe_quiet();
        let push = Envelope::new("push", "core", None, Message::ControlQuietChanged(
            ControlQuietChanged { snapshot: snapshot.clone() },
        ));
        assert!(route_quiet(&push, &client.quiet));
        assert_eq!(changes.recv().await.unwrap().snapshot, snapshot);
        let referenced = Envelope::new("push", "core", Some("ref".into()), push.message.clone());
        assert!(route_quiet(&referenced, &client.quiet));
        assert!(changes.try_recv().is_err());
        let expected = vec![
            Message::ControlQuietGet(ControlQuietGet {}),
            Message::ControlQuietSetManual(ControlQuietSetManual {
                targets: targets.clone(),
                on: true,
            }),
            Message::ControlQuietScheduleSave(ControlQuietScheduleSave {
                schedule: schedule.clone(),
            }),
            Message::ControlQuietScheduleRemove(ControlQuietScheduleRemove { id: "stable".into() }),
            Message::ControlQuietGet(ControlQuietGet {}),
            Message::ControlQuietGet(ControlQuietGet {}),
        ];
        let server = async {
            for (index, message) in expected.into_iter().enumerate() {
                let request = requests.recv().await.unwrap();
                assert_eq!(request.message, message);
                let Reply::Single(tx) = request.reply else { panic!() };
                let reply = match index {
                    4 => Message::ControlQuietResult(ControlQuietResult {
                        ok: false,
                        snapshot: None,
                        code: Some("invalid".into()),
                        message: Some("Horario inválido".into()),
                    }),
                    5 => Message::ControlStyleGet(ControlStyleGet {}),
                    _ => Message::ControlQuietResult(ControlQuietResult {
                        ok: true,
                        snapshot: Some(snapshot.clone()),
                        code: None,
                        message: None,
                    }),
                };
                tx.send(Ok(reply)).unwrap();
            }
        };
        let calls = async {
            assert_eq!(client.quiet_get().await.unwrap(), snapshot);
            assert_eq!(client.quiet_set(targets, true).await.unwrap(), snapshot);
            assert_eq!(client.quiet_schedule_save(schedule).await.unwrap(), snapshot);
            assert_eq!(client.quiet_schedule_remove("stable".into()).await.unwrap(), snapshot);
            assert_eq!(client.quiet_get().await.unwrap_err(), ClientError::Core {
                code: "invalid".into(),
                message: "Horario inválido".into(),
            });
            assert_eq!(client.quiet_get().await.unwrap_err(),
                ClientError::Protocol("unexpected quiet reply".into()));
        };
        tokio::join!(server, calls);
    }

    #[test]
    fn quiet_minor_gate() {
        let message = Message::ControlQuietGet(nova_proto::ControlQuietGet {});
        assert!(quiet_unsupported(&message, nova_proto::QUIET_MINOR - 1));
        assert!(!quiet_unsupported(&message, nova_proto::QUIET_MINOR));
        assert!(!quiet_unsupported(
            &Message::ControlStyleGet(nova_proto::ControlStyleGet {}),
            nova_proto::QUIET_MINOR - 1,
        ));
    }

    #[tokio::test]
    async fn style_requests_and_push_routing() {
        use nova_proto::StyleAvatar;
        let (client, mut requests, _) = chat_test_client();
        let mut changes = client.subscribe_style();
        let push = Envelope::new("push", "core", None, Message::ControlStyleChanged(nova_proto::ControlStyleChanged { avatar: StyleAvatar::Gentleman }));
        assert!(route_style(&push, &client.style));
        assert_eq!(changes.recv().await.unwrap().avatar, StyleAvatar::Gentleman);
        let server = async {
            for expected in [Message::ControlStyleGet(nova_proto::ControlStyleGet {}), Message::ControlStyleSet(nova_proto::ControlStyleSet { avatar: StyleAvatar::Gentleman })] {
                let request = requests.recv().await.unwrap();
                assert_eq!(request.message, expected);
                let Reply::Single(tx) = request.reply else { panic!() };
                tx.send(Ok(Message::ControlStyleResult(nova_proto::ControlStyleResult { avatar: StyleAvatar::Gentleman }))).unwrap();
            }
        };
        let calls = async {
            assert_eq!(client.style_get().await.unwrap(), StyleAvatar::Gentleman);
            assert_eq!(client.style_set(StyleAvatar::Gentleman).await.unwrap(), StyleAvatar::Gentleman);
            assert!(client.style_set(StyleAvatar::Unknown).await.is_err());
        };
        tokio::join!(server, calls);
    }

    #[tokio::test]
    async fn skills_requests_validate_and_return_results() {
        let (client, mut requests, _) = chat_test_client();
        let result = nova_proto::ControlSkillsResult { skills: vec![] };
        let server = async {
            for expected in [
                Message::ControlSkillsGet(nova_proto::ControlSkillsGet { name: None }),
                Message::ControlSkillsGet(nova_proto::ControlSkillsGet { name: Some("x".into()) }),
                Message::ControlSkillSet(nova_proto::ControlSkillSet { name: "x".into(), enabled: false }),
                Message::ControlSkillDelete(nova_proto::ControlSkillDelete { name: "x".into() }),
            ] {
                let request = requests.recv().await.unwrap();
                assert_eq!(request.message, expected);
                let Reply::Single(tx) = request.reply else { panic!("expected single reply") };
                tx.send(Ok(Message::ControlSkillsResult(result.clone()))).unwrap();
            }
        };
        let calls = async {
            assert_eq!(client.skills_get(None).await.unwrap(), result);
            assert_eq!(client.skills_get(Some("x".into())).await.unwrap(), result);
            assert_eq!(client.skill_set("x".into(), false).await.unwrap(), result);
            assert_eq!(client.skill_delete("x".into()).await.unwrap(), result);
            assert!(client.skill_delete("".into()).await.is_err());
        };
        tokio::join!(server, calls);
    }

    #[tokio::test]
    async fn voice_devices_requests_and_push_routing() {
        let (client, mut requests, _) = chat_test_client();
        let mut changes = client.subscribe_voice_devices();
        let result = nova_proto::ControlVoiceDevicesResult { devices: vec![], groups: vec![] };
        let push = Envelope::new("push", "core", None, Message::ControlVoiceDevicesResult(result.clone()));
        assert!(route_voice_devices(&push, &client.voice_devices));
        assert_eq!(changes.recv().await.unwrap(), result);
        let reply = Envelope::new("reply", "core", Some("ref".into()), Message::ControlVoiceDevicesResult(result.clone()));
        assert!(!route_voice_devices(&reply, &client.voice_devices));
        assert!(changes.try_recv().is_err());
        let server = async {
            for expected in [
                Message::ControlVoiceDevicesGet(nova_proto::ControlVoiceDevicesGet {}),
                Message::ControlVoiceGroupPut(nova_proto::ControlVoiceGroupPut { id: None, name: "Group".into(), devices: vec!["device".into()] }),
                Message::ControlVoiceGroupDelete(nova_proto::ControlVoiceGroupDelete { id: "group".into() }),
            ] {
                let request = requests.recv().await.unwrap();
                assert_eq!(request.message, expected);
                let Reply::Single(tx) = request.reply else { panic!("expected single reply") };
                tx.send(Ok(Message::ControlVoiceDevicesResult(result.clone()))).unwrap();
            }
        };
        let calls = async {
            assert_eq!(client.voice_devices().await.unwrap(), result);
            assert_eq!(client.voice_group_put(None, "Group".into(), vec!["device".into()]).await.unwrap(), result);
            assert_eq!(client.voice_group_delete("group".into()).await.unwrap(), result);
        };
        tokio::join!(server, calls);
    }

    #[tokio::test]
    async fn time_zone_requests_and_push_routing() {
        let (client, mut requests, _) = chat_test_client();
        let mut changes = client.subscribe_time_zone();
        let change = nova_proto::ControlTimeZoneChanged { setting: "auto".into(), effective: "UTC".into(), source: "server".into(), server: Some("UTC".into()), location: None };
        let push = Envelope::new("push", "core", None, Message::ControlTimeZoneChanged(change.clone()));
        assert!(route_time_zone(&push, &client.time_zone));
        assert_eq!(changes.recv().await.unwrap(), change);
        let server = async {
            for expected in [Message::ControlTimeZoneGet(nova_proto::ControlTimeZoneGet {}), Message::ControlTimeZoneSet(nova_proto::ControlTimeZoneSet { setting: "UTC".into() })] {
                let request = requests.recv().await.unwrap();
                assert_eq!(request.message, expected);
                let Reply::Single(tx) = request.reply else { panic!("expected single reply") };
                tx.send(Ok(Message::ControlTimeZoneResult(nova_proto::ControlTimeZoneResult { setting: "UTC".into(), effective: "UTC".into(), source: "manual".into(), server: None, location: None }))).unwrap();
            }
        };
        let calls = async {
            assert_eq!(client.time_zone_get().await.unwrap().effective, "UTC");
            assert_eq!(client.time_zone_set("UTC".into()).await.unwrap().setting, "UTC");
        };
        tokio::join!(server, calls);
    }

    #[test]
    fn time_zone_minor_gate() {
        for message in [Message::ControlTimeZoneGet(nova_proto::ControlTimeZoneGet {}), Message::ControlTimeZoneSet(nova_proto::ControlTimeZoneSet { setting: "auto".into() })] {
            assert!(nova_proto::time_zone_unsupported(&message, nova_proto::TIME_ZONE_MINOR - 1));
            assert!(!nova_proto::time_zone_unsupported(&message, nova_proto::TIME_ZONE_MINOR));
        }
    }

    #[tokio::test]
    async fn location_requests_and_push_routing() {
        let (client, mut requests, _) = chat_test_client();
        let mut changes = client.subscribe_location();
        let push = Envelope::new("push", "core", None, Message::ControlLocationChanged(nova_proto::ControlLocationChanged { location: "Villa Ejemplo".into() }));
        assert!(route_location(&push, &client.location));
        assert_eq!(changes.recv().await.unwrap().location, "Villa Ejemplo");
        let server = async {
            for expected in [Message::ControlLocationGet(nova_proto::ControlLocationGet {}), Message::ControlLocationSet(nova_proto::ControlLocationSet { location: "Villa Ejemplo".into() })] {
                let request = requests.recv().await.unwrap();
                assert_eq!(request.message, expected);
                let Reply::Single(tx) = request.reply else { panic!("expected single reply") };
                tx.send(Ok(Message::ControlLocationResult(nova_proto::ControlLocationResult { location: "Villa Ejemplo".into() }))).unwrap();
            }
        };
        let calls = async {
            assert_eq!(client.location().await.unwrap(), "Villa Ejemplo");
            assert_eq!(client.set_location("Villa Ejemplo").await.unwrap(), "Villa Ejemplo");
        };
        tokio::join!(server, calls);
    }

    #[tokio::test]
    async fn set_location_trims_input() {
        let (client, mut requests, _) = chat_test_client();
        let server = async {
            let mut sent = Vec::new();
            for expected in ["Villa Ejemplo", ""] {
                let request = requests.recv().await.unwrap();
                sent.push(request.message);
                let Reply::Single(tx) = request.reply else { panic!("expected single reply") };
                tx.send(Ok(Message::ControlLocationResult(nova_proto::ControlLocationResult { location: expected.into() }))).unwrap();
            }
            sent
        };
        let calls = async {
            (client.set_location("  Villa Ejemplo ").await, client.set_location("   ").await)
        };
        let (sent, (first, second)) = tokio::join!(server, calls);
        assert_eq!(sent, ["Villa Ejemplo", ""].map(|location| Message::ControlLocationSet(nova_proto::ControlLocationSet { location: location.into() })));
        assert_eq!(first.unwrap(), "Villa Ejemplo");
        assert_eq!(second.unwrap(), "");
    }

    #[test]
    fn location_minor_gate() {
        for message in [Message::ControlLocationGet(nova_proto::ControlLocationGet {}), Message::ControlLocationSet(nova_proto::ControlLocationSet { location: "".into() })] {
            assert!(location_unsupported(&message, nova_proto::LOCATION_MINOR - 1));
            assert!(!location_unsupported(&message, nova_proto::LOCATION_MINOR));
        }
    }

    #[tokio::test]
    async fn settings_requests_and_push_routing() {
        let (client, mut requests, _) = chat_test_client();
        let mut changes = client.subscribe_settings();
        let push = Envelope::new("push", "core", None, Message::ControlSettingsChanged(nova_proto::ControlSettingsChanged { persona: "neutral".into() }));
        assert!(route_settings(&push, &client.settings));
        assert_eq!(changes.recv().await.unwrap().persona, "neutral");
        let server = async {
            for expected in [Message::ControlSettingsGet(nova_proto::ControlSettingsGet {}), Message::ControlSettingsSet(nova_proto::ControlSettingsSet { persona: "neutral".into() })] {
                let request = requests.recv().await.unwrap();
                assert_eq!(request.message, expected);
                let Reply::Single(tx) = request.reply else { panic!("expected single reply") };
                tx.send(Ok(Message::ControlSettingsResult(nova_proto::ControlSettingsResult { persona: "neutral".into() }))).unwrap();
            }
        };
        let calls = async {
            assert_eq!(client.settings_get().await.unwrap(), "neutral");
            assert_eq!(client.settings_set("neutral").await.unwrap(), "neutral");
            assert!(client.settings_set("gentle").await.is_err());
        };
        tokio::join!(server, calls);
    }

    #[tokio::test]
    async fn conversations_use_dedicated_requests_and_return_results() {
        let (requests, mut rx) = mpsc::channel::<Request>(4);
        let (cancellations, _) = mpsc::channel(1);
        let (_, state) = watch::channel(ConnState::Connected);
        let (attention, _) = broadcast::channel(1);
        let (chat_push, _) = broadcast::channel(1);
        let (presence, _) = mpsc::channel(1);
        let client = ControlClient { device_id: "control".into(), uploads: tokio::sync::Mutex::new(HashMap::new()), requests, cancellations, state, attention, desktop: watch::channel(nova_proto::ControlDesktopChanged { pending: vec![], active: vec![], queue: vec![] }).1, schedule: watch::channel(vec![]).1, email: watch::channel(vec![]).1, chat_push, turns: broadcast::channel(1).0, conversation: broadcast::channel(1).0, settings: broadcast::channel(1).0, location: broadcast::channel(1).0, time_zone: broadcast::channel(1).0, voice_devices: broadcast::channel(1).0, style: broadcast::channel(1).0, quiet: broadcast::channel(1).0, brain_model: broadcast::channel(1).0, presence, voice: broadcast::channel(1).0, voice_cmds: mpsc::channel(1).0, voice_epoch: watch::channel(Some(1)).1, mcp: watch::channel(vec![]).1, secrets: watch::channel(SecretSnapshot::default()).1, outgoing: OutgoingState::new(), received_files: watch::channel(vec![]).1 };
        let page: nova_proto::Value = r#"{"items":[],"next_cursor":null}"#.parse().unwrap();
        let new: nova_proto::Value = r#"{"id":"new"}"#.parse().unwrap();
        let old: nova_proto::Value = r#"{"id":"old","messages":[{"role":"user","text":"hi"},{"role":"assistant","text":"hello"}]}"#.parse().unwrap();
        let server = async {
            for (expected, result) in [
                (Message::ControlBrainList(nova_proto::ControlBrainList { cursor: Some("next".into()) }), page.clone()),
                (Message::ControlBrainNew(nova_proto::ControlBrainNew {}), new.clone()),
                (Message::ControlBrainSwitch(nova_proto::ControlBrainSwitch { id: "old".into() }), old.clone()),
            ] {
                let request = rx.recv().await.unwrap();
                assert_eq!(request.message, expected);
                if let Reply::Single(tx) = request.reply {
                    tx.send(Ok(Message::ControlBrainResult(nova_proto::ControlBrainResult { result }))).unwrap();
                } else { panic!("expected single reply"); }
            }
        };
        let calls = async {
            assert_eq!(client.conversation_list(Some("next".into())).await.unwrap(), page);
            assert_eq!(client.conversation_new().await.unwrap(), new);
            assert_eq!(client.conversation_switch("old".into()).await.unwrap(), old);
        };
        tokio::join!(server, calls);
    }

    #[tokio::test]
    async fn conversation_reply_shapes_are_operation_specific() {
        let (requests, mut rx) = mpsc::channel::<Request>(4);
        let (cancellations, _) = mpsc::channel(1);
        let (_, state) = watch::channel(ConnState::Connected);
        let (attention, _) = broadcast::channel(1);
        let (chat_push, _) = broadcast::channel(1);
        let (presence, _) = mpsc::channel(1);
        let client = ControlClient { device_id: "control".into(), uploads: tokio::sync::Mutex::new(HashMap::new()), requests, cancellations, state, attention, desktop: watch::channel(nova_proto::ControlDesktopChanged { pending: vec![], active: vec![], queue: vec![] }).1, schedule: watch::channel(vec![]).1, email: watch::channel(vec![]).1, chat_push, turns: broadcast::channel(1).0, conversation: broadcast::channel(1).0, settings: broadcast::channel(1).0, location: broadcast::channel(1).0, time_zone: broadcast::channel(1).0, voice_devices: broadcast::channel(1).0, style: broadcast::channel(1).0, quiet: broadcast::channel(1).0, brain_model: broadcast::channel(1).0, presence, voice: broadcast::channel(1).0, voice_cmds: mpsc::channel(1).0, voice_epoch: watch::channel(Some(1)).1, mcp: watch::channel(vec![]).1, secrets: watch::channel(SecretSnapshot::default()).1, outgoing: OutgoingState::new(), received_files: watch::channel(vec![]).1 };
        let id: nova_proto::Value = r#"{"id":"i"}"#.parse().unwrap();
        let switch: nova_proto::Value = r#"{"id":"i","messages":[]}"#.parse().unwrap();
        let page: nova_proto::Value = r#"{"items":[],"next_cursor":null}"#.parse().unwrap();
        let invalid: nova_proto::Value = r#"{"id":"i","messages":[{"role":"tool","text":"x"}]}"#.parse().unwrap();
        let server = async {
            let wrong_id: nova_proto::Value = r#"{"id":"other"}"#.parse().unwrap();
            let wrong_history: nova_proto::Value = r#"{"id":"other","messages":[]}"#.parse().unwrap();
            for result in [id.clone(), switch.clone(), page.clone(), invalid, switch.clone(), id.clone(), wrong_id, wrong_history] {
                let request = rx.recv().await.unwrap();
                if let Reply::Single(tx) = request.reply {
                    tx.send(Ok(Message::ControlBrainResult(nova_proto::ControlBrainResult { result }))).unwrap();
                } else { panic!("expected single reply"); }
            }
        };
        let calls = async {
            assert_eq!(client.conversation_switch("i".into()).await.unwrap(), switch);
            for result in [
                client.conversation_new().await,
                client.conversation_switch("i".into()).await,
                client.conversation_switch("i".into()).await,
                client.conversation_list(None).await,
                client.conversation_list(None).await,
                client.conversation_switch("i".into()).await,
                client.conversation_switch("i".into()).await,
            ] {
                assert_eq!(result, Err(ClientError::Protocol("unexpected brain conversation reply".into())));
            }
        };
        tokio::join!(server, calls);
    }

    #[test]
    fn routes_chat_push_events() {
        use nova_proto::{ControlChatOrigin, ControlChatPush, ControlChatPushKind};
        let (tx, mut rx) = broadcast::channel(4);
        for (kind, expected) in [
            (
                ControlChatPushKind::Delta,
                ChatEvent::Delta {
                    text: "hello".into(),
                },
            ),
            (
                ControlChatPushKind::Final,
                ChatEvent::Final {
                    text: "hello".into(),
                    aborted: true,
                },
            ),
            (
                ControlChatPushKind::Error,
                ChatEvent::Error {
                    code: "failed".into(),
                    message: "oops".into(),
                },
            ),
        ] {
            let message = Message::ControlChatPush(ControlChatPush {
                chat_id: "chat".into(),
                kind,
                text: Some("hello".into()),
                aborted: Some(true),
                code: Some("failed".into()),
                message: Some("oops".into()),
                origin: ControlChatOrigin::Nova,
                asks: None,
            });
            assert!(route_chat_push(&message, &tx));
            assert_eq!(
                rx.try_recv().unwrap(),
                ChatPush {
                    chat_id: "chat".into(),
                    event: expected,
                    origin: "nova".into(),
                    asks: None,
                }
            );
        }
    }

    #[test]
    fn presence_requires_minor_seven() {
        assert_eq!(presence_message(6, true), None);
        assert_eq!(
            presence_message(7, true),
            Some(Message::ControlPresence(nova_proto::ControlPresence {
                active: true
            }))
        );
        assert_eq!(
            presence_message(7, false),
            Some(Message::ControlPresence(nova_proto::ControlPresence {
                active: false
            }))
        );
    }

    #[test]
    fn backoff_requires_stable_link_or_successful_reply() {
        assert!(!reset_backoff(Duration::from_secs(0), false));
        assert!(!reset_backoff(Duration::from_secs(29), false));
        assert!(reset_backoff(Duration::from_secs(30), false));
        assert!(reset_backoff(Duration::ZERO, true));
    }

    #[test]
    fn id_failure_publishes_offline() {
        let (state, rx) = watch::channel(ConnState::Connecting);
        let error = ClientError::Protocol("randomness unavailable".into());
        assert_eq!(initial_id(Err(error.clone()), &state), Err(error.clone()));
        assert_eq!(
            *rx.borrow(),
            ConnState::Offline {
                reason: error.to_string()
            }
        );
    }

    #[tokio::test]
    async fn invalid_voice_command_is_rejected_on_ack() {
        let (ack, result) = oneshot::channel();
        assert!(prepare_voice_message(&Message::ControlSettingsGet(nova_proto::ControlSettingsGet {}), ack).is_none());
        assert_eq!(result.await.unwrap(), Err(ClientError::Protocol("invalid fire-and-forget voice command".into())));
    }
    #[test]
    fn voice_command_identity_rejects_non_voice_messages() {
        assert_eq!(voice_command_identity(&Message::ControlVoiceSet(nova_proto::ControlVoiceSet { speak: true })), Ok((VoiceCommandKind::SetVoice, None)));
        assert_eq!(voice_command_identity(&Message::ControlListenCancel(nova_proto::ControlListenCancel { stream_id: 17 })), Ok((VoiceCommandKind::ListenCancel, Some(17))));
        assert_eq!(voice_command_identity(&Message::ControlSettingsGet(nova_proto::ControlSettingsGet {})), Err(ClientError::Protocol("invalid fire-and-forget voice command".into())));
    }
    #[test]
    fn address_hosts_strip_ipv6_brackets() {
        assert_eq!(address_host("[::1]:7443"), Some("::1"));
        assert_eq!(address_host("192.0.2.20:7443"), Some("192.0.2.20"));
        assert_eq!(address_host("host:7443"), Some("host"));
    }

    #[tokio::test]
    async fn attention_answer_sends_id_and_value_without_resolve() {
        let (client, mut requests, _) = chat_test_client();
        let server = async {
            let request = requests.recv().await.unwrap();
            assert_eq!(request.message, Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None, attention_id: 7, value: "yes".into() }));
            let Reply::Single(tx) = request.reply else { panic!("expected reply") };
            tx.send(Ok(Message::ControlAttentionAnswerResult(nova_proto::SessionAnswerResult { ok: true }))).unwrap();
        };
        let call = async { client.attention_answer(7, "yes".into(), None, vec![]).await.unwrap(); };
        tokio::join!(server, call);
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn attention_answer_result_requires_confirmed_success() {
        assert_eq!(attention_answer_result(Message::ControlAttentionAnswerResult(nova_proto::SessionAnswerResult { ok: true })), Ok(()));
        assert!(matches!(attention_answer_result(Message::ControlAttentionAnswerResult(nova_proto::SessionAnswerResult { ok: false })), Err(ClientError::Core { .. })));
        assert!(matches!(attention_answer_result(Message::ControlAttentionResolveResult(nova_proto::SessionCloseResult { ok: true })), Err(ClientError::Protocol(_))));
    }

    #[test]
    fn resolve_refusal_is_core_error() {
        assert_eq!(
            attention_resolve_result(Message::ControlAttentionResolveResult(
                nova_proto::SessionCloseResult { ok: false }
            )),
            Err(ClientError::Core {
                code: "refused".into(),
                message: "core refused the attention resolve".into()
            })
        );
        assert_eq!(
            attention_resolve_result(Message::ControlAttentionResolveResult(
                nova_proto::SessionCloseResult { ok: true }
            )),
            Ok(())
        );
    }

    #[test]
    fn no_screen_error_preserves_wire_code_and_message() {
        let error = ClientError::Core {
            code: wire_code(ErrorCode::NoScreen).into(),
            message: "Ese equipo no tiene pantalla".into(),
        };
        assert_eq!(error_parts(error), ("no_screen".into(), "Ese equipo no tiene pantalla".into()));
        assert_eq!(wire_code(ErrorCode::Denied), "denied");
    }

    #[test]
    fn core_error_parts_preserve_code_and_message() {
        let error = ClientError::Core {
            code: wire_code(ErrorCode::Denied).into(),
            message: "not allowed".into(),
        };
        assert_eq!(error_parts(error), ("denied".into(), "not allowed".into()));
    }

    #[test]
    fn refusal_preserves_code_and_describes_refusal() {
        assert_eq!(
            refusal_error(ErrorCode::Unsupported),
            ClientError::Core {
                code: "unsupported".into(),
                message: "request refused: unsupported".into(),
            }
        );
    }
}
