//! Phase-1 message kinds (design §6.2).

use crate::caps::Capabilities;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// A message whose `type` this crate does not know (a newer minor, or a kind
/// such as `control.*` that phase 1 does not define). Never fatal (design
/// nova-control §5.1): the raw type string and payload are kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnknownMessage {
    /// The raw `type` string as received.
    pub type_name: String,
    /// The raw payload (`null` when the envelope carried none).
    pub payload: Value,
}

/// One list of kinds drives the enum, (de)serialization and the per-kind list
/// of payload fields this crate understands (used by `crit`).
macro_rules! messages {
    ($($variant:ident($ty:ty) = $name:literal [$($field:literal),* $(,)?]),* $(,)?) => {
        /// A message kind with its payload, tagged by `type` / `payload` on the wire.
        // `Hello` carries optional capabilities; boxing would make every consumer deref for a rare case.
        #[allow(clippy::large_enum_variant)]
        #[derive(Debug, Clone, PartialEq)]
        pub enum Message {
            $($variant($ty),)*
            /// Any `type` not listed above.
            Unknown(UnknownMessage),
        }

        impl Message {
            /// Every wire `type` this crate decodes to a typed variant. A
            /// [`Message::Unknown`] never carries one of these names when it was
            /// decoded; consumers that classify by `type` use this to guard against drift.
            pub const KNOWN_TYPES: &'static [&'static str] = &[$($name),*];

            /// The wire `type` string.
            pub fn type_name(&self) -> &str {
                match self {
                    $(Message::$variant(_) => $name,)*
                    Message::Unknown(u) => &u.type_name,
                }
            }

            /// Payload fields this crate understands for this kind. Empty for
            /// [`Message::Unknown`]: nothing in an unknown kind is understood.
            pub fn understood_fields(&self) -> &'static [&'static str] {
                match self {
                    $(Message::$variant(_) => &[$($field),*],)*
                    Message::Unknown(_) => &[],
                }
            }
        }

        impl Serialize for Message {
            fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeStruct;
                let mut st = ser.serialize_struct("Message", 2)?;
                st.serialize_field("type", self.type_name())?;
                match self {
                    $(Message::$variant(p) => st.serialize_field("payload", p)?,)*
                    Message::Unknown(u) => st.serialize_field("payload", &u.payload)?,
                }
                st.end()
            }
        }

        impl Message {
            /// Build a message from its wire `type` and raw payload. Crate-private:
            /// `Message` has no public `Deserialize`, so the only way to decode
            /// is [`decode_frame`](crate::decode_frame)/[`decode_line`](crate::decode_line),
            /// which reject duplicate keys first.
            pub(crate) fn from_parts(
                type_name: String,
                payload: Value,
            ) -> Result<Self, serde_json::Error> {
                match type_name.as_str() {
                    $($name => serde_json::from_value::<$ty>(payload).map(Message::$variant),)*
                    _ => Ok(Message::Unknown(UnknownMessage { type_name, payload })),
                }
            }
        }
    };
}

messages! {
    Hello(Hello) = "hello" ["node_id", "client_version", "protocol_version", "protocol_minor", "os", "child_nodes", "app", "capabilities"],
    HelloAck(HelloAck) = "hello_ack" ["accepted_version", "accepted_minor", "heartbeat_interval_secs", "server_time_ms", "features", "limits"],
    Heartbeat(Heartbeat) = "heartbeat" ["timestamp_ms"],
    InventoryRequest(InventoryRequest) = "inventory.request" [],
    InventoryReport(InventoryReport) = "inventory.report" ["hostname", "os", "os_version", "arch", "user", "cpu_cores", "ram_total_bytes", "disk_total_bytes", "ips", "tools"],
    ExecRequest(ExecRequest) = "exec.request" ["command", "cwd", "env", "stdin", "timeout_secs", "max_output_bytes"],
    ExecStream(ExecStream) = "exec.stream" ["stream", "chunk", "seq"],
    ExecStdin(ExecStdin) = "exec.stdin" ["chunk", "eof"],
    ExecCancel(ExecCancel) = "exec.cancel" [],
    ExecResult(ExecResult) = "exec.result" ["exit_code", "signal", "duration_ms", "truncated", "timed_out", "cancelled"],
    FsList(FsList) = "fs.list" ["path"],
    FsStat(FsStat) = "fs.stat" ["path"],
    FsStatResult(FsStatResult) = "fs.stat.result" ["kind", "size", "mtime_ms", "unix_mode", "readonly"],
    FsRead(FsRead) = "fs.read" ["path", "offset", "length"],
    FsWrite(FsWrite) = "fs.write" ["path", "data", "seq", "unix_mode", "write_mode", "last", "transfer"],
    FsMkdir(FsMkdir) = "fs.mkdir" ["path", "parents", "unix_mode"],
    FsResult(FsResult) = "fs.result" ["entries", "data", "seq", "last"],
    SessionList(SessionList) = "session.list" [],
    SessionListResult(SessionListResult) = "session.list.result" ["sessions"],
    SessionOpen(SessionOpen) = "session.open" ["cwd", "title", "prompt"],
    SessionOpenResult(SessionOpenResult) = "session.open.result" ["session"],
    SessionSend(SessionSend) = "session.send" ["session", "message"],
    SessionSendResult(SessionSendResult) = "session.send.result" ["accepted"],
    SessionRead(SessionRead) = "session.read" ["session", "since_seq", "max"],
    SessionReadResult(SessionReadResult) = "session.read.result" ["state", "seq", "records", "questions"],
    SessionAnswer(SessionAnswer) = "session.answer" ["session", "question", "confirmed", "value", "values", "cancelled", "following"],
    SessionAnswerResult(SessionAnswerResult) = "session.answer.result" ["ok"],
    SessionAnswerVerified(SessionAnswer) = "session.answer.verified" ["session", "question", "confirmed", "value", "values", "cancelled", "following"],
    SessionAnswerVerifiedResult(SessionAnswerResult) = "session.answer.verified.result" ["ok"],
    SessionClose(SessionClose) = "session.close" ["session"],
    SessionCloseResult(SessionCloseResult) = "session.close.result" ["ok"],
    AttentionEvent(AttentionEvent) = "attention.event" ["session", "kind", "title", "cwd", "since", "detail", "question_id", "options", "question", "update_only"],
    ControlListenStart(ControlListenStart) = "control.listen.start" ["format", "rate", "channels", "max_ms", "wake"],
    ControlListenCancel(ControlListenCancel) = "control.listen.cancel" ["stream_id"],
    ControlSpeakCancel(ControlSpeakCancel) = "control.speak.cancel" ["stream_id"],
    ControlSpeakDone(ControlSpeakDone) = "control.speak.done" ["stream_id"],
    ControlVoiceSet(ControlVoiceSet) = "control.voice.set" ["speak"],
    ControlSkillsGet(ControlSkillsGet) = "control.skills.get" ["name"],
    ControlSkillsResult(ControlSkillsResult) = "control.skills.result" ["skills"],
    ControlSkillSet(ControlSkillSet) = "control.skill.set" ["name", "enabled"],
    ControlSkillDelete(ControlSkillDelete) = "control.skill.delete" ["name"],
    ControlVoiceDevicesGet(ControlVoiceDevicesGet) = "control.voice.devices.get" [],
    ControlVoiceDevicesResult(ControlVoiceDevicesResult) = "control.voice.devices.result" ["devices", "groups"],
    ControlVoiceGroupPut(ControlVoiceGroupPut) = "control.voice.group.put" ["id", "name", "devices"],
    ControlVoiceGroupDelete(ControlVoiceGroupDelete) = "control.voice.group.delete" ["id"],
    ControlListenAccept(ControlListenAccept) = "control.listen.accept" ["stream_id", "codec", "sample_rate", "frame_ms", "max_secs"],
    ControlListenReject(ControlListenReject) = "control.listen.reject" ["reason"],
    ControlListenEnd(ControlListenEnd) = "control.listen.end" ["stream_id", "reason"],
    ControlTranscript(ControlTranscript) = "control.transcript" ["stream_id", "text", "final", "provider"],
    ControlSpeakStart(ControlSpeakStart) = "control.speak.start" ["turn_id", "stream_id", "codec", "sample_rate", "text"],
    ControlSpeakEnd(ControlSpeakEnd) = "control.speak.end" ["stream_id", "reason"],
    CertRenew(CertRenew) = "cert.renew" ["csr", "nonce"],
    CertRenewResult(CertRenewResult) = "cert.renew.result" ["bundle", "reason"],
    TrustUpdate(TrustUpdate) = "trust.update" ["next_ca", "signature"],
    TrustUpdateResult(TrustUpdateResult) = "trust.update.result" ["fingerprint", "ok", "reason"],
    ControlFilesTargets(ControlFilesTargets) = "control.files.targets" [],
    ControlFilesTargetsResult(ControlFilesTargetsResult) = "control.files.targets.result" ["nodes", "controls"],
    ControlFilesAttachmentRead(ControlFilesAttachmentRead) = "control.files.attachment.read" ["path", "offset"],
    ControlFilesAttachmentResult(ControlFilesAttachmentResult) = "control.files.attachment.result" ["ok", "data", "size", "mime", "error"],
    ControlSecretList(ControlSecretList) = "control.secret.list" [],
    ControlSecretUpsert(ControlSecretUpsert) = "control.secret.upsert" ["create", "name", "value", "destinations"],
    ControlSecretDelete(ControlSecretDelete) = "control.secret.delete" ["name"],
    ControlSecretResult(ControlSecretResult) = "control.secret.result" ["ok", "secrets", "secret", "error"],
    ControlSecretChanged(ControlSecretChanged) = "control.secret.changed" ["secrets"],
    ControlMcpList(ControlMcpList) = "control.mcp.list" [],
    ControlMcpUpsert(ControlMcpUpsert) = "control.mcp.upsert" ["server"],
    ControlMcpDelete(ControlMcpId) = "control.mcp.delete" ["id"],
    ControlMcpTest(ControlMcpId) = "control.mcp.test" ["id"],
    ControlMcpResult(ControlMcpResult) = "control.mcp.result" ["ok", "servers", "server", "tools", "error"],
    ControlMcpChanged(ControlMcpChanged) = "control.mcp.changed" ["servers"],
    ControlEmailAccounts(ControlEmailAccounts) = "control.email.accounts" [],
    ControlEmailUpsert(ControlEmailUpsert) = "control.email.upsert" ["account"],
    ControlEmailDelete(ControlEmailId) = "control.email.delete" ["id"],
    ControlEmailTest(ControlEmailId) = "control.email.test" ["id"],
    ControlEmailResult(ControlEmailResult) = "control.email.result" ["ok", "accounts", "account", "test", "error"],
    ControlEmailChanged(ControlEmailChanged) = "control.email.changed" ["accounts"],
    ControlScheduleList(ControlScheduleList) = "control.schedule.list" [],
    ControlScheduleUpsert(ControlScheduleUpsert) = "control.schedule.upsert" ["task"],
    ControlScheduleDelete(ControlScheduleId) = "control.schedule.delete" ["id"],
    ControlScheduleEnable(ControlScheduleEnable) = "control.schedule.enable" ["id", "enabled"],
    ControlScheduleRunNow(ControlScheduleId) = "control.schedule.run_now" ["id"],
    ControlScheduleRuns(ControlScheduleRuns) = "control.schedule.runs" ["id", "limit"],
    ControlScheduleResult(ControlScheduleResult) = "control.schedule.result" ["ok", "tasks", "task", "runs", "error"],
    ControlScheduleChanged(ControlScheduleChanged) = "control.schedule.changed" ["tasks"],
    ControlQuietGet(ControlQuietGet) = "control.quiet.get" [],
    ControlQuietSetManual(ControlQuietSetManual) = "control.quiet.set_manual"
        ["targets", "on"],
    ControlQuietScheduleSave(ControlQuietScheduleSave) = "control.quiet.schedule.save"
        ["schedule"],
    ControlQuietScheduleRemove(ControlQuietScheduleRemove) = "control.quiet.schedule.remove"
        ["id"],
    ControlQuietResult(ControlQuietResult) = "control.quiet.result"
        ["ok", "snapshot", "code", "message"],
    ControlQuietChanged(ControlQuietChanged) = "control.quiet.changed" ["snapshot"],
    ControlStyleGet(ControlStyleGet) = "control.style.get" [],
    ControlStyleSet(ControlStyleSet) = "control.style.set" ["avatar"],
    ControlStyleResult(ControlStyleResult) = "control.style.result" ["avatar"],
    ControlStyleChanged(ControlStyleChanged) = "control.style.changed" ["avatar"],
    ControlLocationGet(ControlLocationGet) = "control.location.get" [],
    ControlLocationSet(ControlLocationSet) = "control.location.set" ["location"],
    ControlLocationResult(ControlLocationResult) = "control.location.result" ["location"],
    ControlLocationChanged(ControlLocationChanged) = "control.location.changed" ["location"],
    ControlTimeZoneGet(ControlTimeZoneGet) = "control.timezone.get" [],
    ControlTimeZoneSet(ControlTimeZoneSet) = "control.timezone.set" ["setting"],
    ControlTimeZoneResult(ControlTimeZoneResult) = "control.timezone.result" ["setting", "effective", "source", "server", "location"],
    ControlTimeZoneChanged(ControlTimeZoneChanged) = "control.timezone.changed" ["setting", "effective", "source", "server", "location"],
    ControlSettingsGet(ControlSettingsGet) = "control.settings.get" [],
    ControlSettingsResult(ControlSettingsResult) = "control.settings.result" ["persona"],
    ControlSettingsSet(ControlSettingsSet) = "control.settings.set" ["persona"],
    ControlSettingsChanged(ControlSettingsChanged) = "control.settings.changed" ["persona"],
    ControlBrainOptionsGet(ControlBrainOptionsGet) = "control.brain.options.get" [],
    ControlBrainOptionsResult(ControlBrainOptionsResult) = "control.brain.options.result" ["models", "current", "selected", "levels", "fallback"],
    ControlBrainModelSet(ControlBrainModel) = "control.brain.model.set" ["provider", "model", "level"],
    ControlBrainModelResult(ControlBrainModel) = "control.brain.model.result" ["provider", "model", "level"],
    ControlBrainModelChanged(ControlBrainModel) = "control.brain.model.changed" ["provider", "model", "level"],
    ControlBrainList(ControlBrainList) = "control.brain.list" ["cursor"],
    ControlBrainNew(ControlBrainNew) = "control.brain.new" [],
    ControlBrainSwitch(ControlBrainSwitch) = "control.brain.switch" ["id"],
    ControlBrainResult(ControlBrainResult) = "control.brain.result" ["result"],
    ControlConversationHistory(ControlConversationHistory) = "control.conversation.history" [],
    ControlConversationHistoryResult(ControlConversationHistoryResult) = "control.conversation.history.result" ["id", "messages", "last_turn_id", "running_turn_id"],
    ControlConversationChanged(ControlConversationChanged) = "control.conversation.changed" ["id", "messages", "origin"],
    ControlPresence(ControlPresence) = "control.presence" ["active"],
    ControlChatPush(ControlChatPush) = "control.chat.push" ["chat_id", "kind", "text", "aborted", "code", "message", "origin", "asks"],
    ControlTurnEvent(ControlTurnEvent) = "control.turn.event" ["conversation_id", "turn_id", "origin", "kind", "text", "tool", "aborted", "code", "message", "position"],
    ControlTextInput(ControlTextInput) = "control.text.input" ["text", "timeout_secs"],
    ControlTextCancel(ControlTextCancel) = "control.text.cancel" ["ref", "turn_id"],
    ControlTextReply(ControlTextReply) = "control.text.reply" ["ref", "kind", "text", "tool", "aborted", "code", "message", "turn_id"],
    ControlAttentionList(ControlAttentionList) = "control.attention.list" ["all"],
    ControlAttentionListResult(ControlAttentionListResult) = "control.attention.list.result" ["items", "counts"],
    ControlAttentionResolve(ControlAttentionResolve) = "control.attention.resolve" ["attention_id", "note", "dismiss"],
    ControlAttentionAnswer(ControlAttentionAnswer) = "control.attention.answer" ["attention_id", "value", "values", "following"],
    ControlAttentionAnswerResult(SessionAnswerResult) = "control.attention.answer.result" ["ok"],
    ControlAttentionResolveResult(SessionCloseResult) = "control.attention.resolve.result" ["ok"],
    ControlAttentionChanged(ControlAttentionChanged) = "control.attention.changed" ["counts", "item", "resolved_ids"],
    ControlSessionList(ControlSessionList) = "control.session.list" ["node"],
    ControlSessionListResult(SessionListResult) = "control.session.list.result" ["sessions"],
    ControlSessionOpen(ControlSessionOpen) = "control.session.open" ["node", "cwd", "title", "prompt"],
    ControlSessionOpenResult(SessionOpenResult) = "control.session.open.result" ["session"],
    ControlSessionSend(ControlSessionSend) = "control.session.send" ["node", "session", "message"],
    ControlSessionSendResult(SessionSendResult) = "control.session.send.result" ["accepted"],
    ControlSessionRead(ControlSessionRead) = "control.session.read" ["node", "session", "since_seq", "max"],
    ControlSessionReadResult(SessionReadResult) = "control.session.read.result" ["state", "seq", "records", "questions"],
    ControlSessionAnswer(ControlSessionAnswer) = "control.session.answer" ["node", "session", "question", "confirmed", "value", "values", "cancelled", "following"],
    ControlSessionAnswerResult(SessionAnswerResult) = "control.session.answer.result" ["ok"],
    ControlSessionClose(ControlSessionClose) = "control.session.close" ["node", "session"],
    ControlSessionCloseResult(SessionCloseResult) = "control.session.close.result" ["ok"],
    NodeDesktopCall(NodeDesktopCall) = "node.desktop.call" ["call_id", "caller", "op", "args"],
    NodeDesktopResult(NodeDesktopResult) = "node.desktop.result" ["call_id", "ok", "result", "error"],
    DesktopOpen(DesktopOpen) = "desktop.open" ["session", "controller", "purple_border"],
    DesktopClose(DesktopClose) = "desktop.close" ["session", "reason"],
    DesktopScreenshot(DesktopScreenshot) = "desktop.screenshot" ["session", "display", "max_dimension"],
    DesktopScreenshotResult(DesktopScreenshotResult) = "desktop.screenshot.result" ["session", "png", "width", "height", "display"],
    DesktopPointerMove(DesktopPointerMove) = "desktop.pointer.move" ["session", "x", "y"],
    DesktopPointerClick(DesktopPointerClick) = "desktop.pointer.click" ["session", "button", "count"],
    DesktopPointerScroll(DesktopPointerScroll) = "desktop.pointer.scroll" ["session", "x", "y"],
    DesktopKey(DesktopKey) = "desktop.key" ["session", "key", "modifiers"],
    DesktopType(DesktopType) = "desktop.type" ["session", "text"],
    DesktopLaunch(DesktopLaunch) = "desktop.launch" ["session", "program", "args"],
    DesktopExec(DesktopExec) = "desktop.exec" ["session", "request"],
    DesktopExecStream(DesktopExecStream) = "desktop.exec.stream" ["session", "stream", "chunk", "seq"],
    DesktopExecResult(DesktopExecResult) = "desktop.exec.result" ["session", "exit_code", "signal", "duration_ms", "truncated", "timed_out", "cancelled"],
    DesktopResult(DesktopResult) = "desktop.result" ["session", "ok"],
    ControlDesktopRequest(ControlDesktopRequest) = "control.desktop.request" ["request_id", "node", "controller"],
    ControlDesktopAnswer(ControlDesktopAnswer) = "control.desktop.answer" ["request_id", "accept"],
    ControlDesktopStop(ControlDesktopStop) = "control.desktop.stop" ["node"],
    ControlDesktopList(ControlDesktopList) = "control.desktop.list" [],
    ControlDesktopDequeue(ControlDesktopDequeue) = "control.desktop.dequeue" ["queue_id"],
    ControlDesktopChanged(ControlDesktopChanged) = "control.desktop.changed" ["pending", "active", "queue"],
    FileFetch(FileFetch) = "file.fetch" ["transfer_id", "path", "to", "dest_path"],
    FileOffer(FileOffer) = "file.offer" ["transfer_id", "name", "size", "sha256", "mime", "from", "to", "path", "conversation", "session", "note"],
    FileAccept(FileAccept) = "file.accept" ["transfer_id", "offset"],
    FileReject(FileReject) = "file.reject" ["transfer_id", "code", "message"],
    FileChunk(FileChunk) = "file.chunk" ["transfer_id", "offset", "data"],
    FileAck(FileAck) = "file.ack" ["transfer_id", "offset"],
    FileDone(FileDone) = "file.done" ["transfer_id"],
    FileResult(FileResult) = "file.result" ["transfer_id", "ok", "path", "error"],
    FileCancel(FileCancel) = "file.cancel" ["transfer_id", "reason"],
    FileStatus(FileStatus) = "file.status" ["transfer_id", "state", "path", "error"],
    Error(ErrorPayload) = "error" ["code", "message", "ref"],
}

/// A party addressed through the core relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilePartyKind { Core, Node, Control }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileParty {
    pub kind: FilePartyKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileFetch {
    pub transfer_id: String,
    pub path: String,
    pub to: FileParty,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest_path: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileOffer {
    pub transfer_id: String, pub name: String, pub size: u64, pub sha256: String,
    pub mime: String, pub from: FileParty, pub to: FileParty,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileAccept { pub transfer_id: String, pub offset: u64 }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileReject { pub transfer_id: String, pub code: String, pub message: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileChunk { pub transfer_id: String, pub offset: u64, pub data: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileAck { pub transfer_id: String, pub offset: u64 }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileDone { pub transfer_id: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileResult {
    pub transfer_id: String, pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileCancel { pub transfer_id: String, pub reason: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileStatus {
    pub transfer_id: String, pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Transfer limits and lexical validation, independent of the host OS.
pub const MAX_FILE_SIZE: u64 = 100 * 1024 * 1024;
pub const MAX_FILE_CHUNK_SIZE: usize = 256 * 1024;
pub fn valid_file_session(session: &str) -> bool { !session.is_empty() && session.len() <= 128 && !session.chars().any(char::is_control) }
pub fn valid_file_note(note: &str) -> bool { note.len() <= 4096 }
pub fn valid_file_size(size: u64) -> bool { size <= MAX_FILE_SIZE }
pub fn valid_file_chunk_size(size: usize) -> bool { size <= MAX_FILE_CHUNK_SIZE }
pub fn valid_file_sha256(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}
pub fn valid_file_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name.len() <= 255 && !name.contains("..")
        && !name.contains(['/', '\\', '\0'])
}
pub fn valid_file_path(path: &str) -> bool {
    let b = path.as_bytes();
    let absolute = path.starts_with('/') || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\');
    absolute && path.len() <= 4096 && !path.contains('\0')
        && !path.split(['/', '\\']).any(|part| part == "..")
}
pub fn valid_file_party(party: &FileParty) -> bool {
    match party.kind {
        FilePartyKind::Core => party.id.as_ref().is_none_or(|id| !id.is_empty()),
        FilePartyKind::Node | FilePartyKind::Control => party.id.as_ref().is_some_and(|id| !id.is_empty()),
    }
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

fn is_false(value: &bool) -> bool {
    !value
}

/// client → core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub node_id: String,
    pub client_version: String,
    pub protocol_version: u64,
    pub os: String,
    pub child_nodes: Vec<String>,
    /// Sender's highest minor version; absent (phase-1 peers) means 0, and 0
    /// is omitted from the wire.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub protocol_minor: u64,
    /// Which program connects (`client` or `control`). Informational only: the
    /// role comes from the certificate, never from `hello`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// I/O capabilities (used by `nova-control`). They never grant authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Capabilities>,
}

/// core → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HelloAck {
    pub accepted_version: u64,
    pub heartbeat_interval_secs: u64,
    /// Server time, milliseconds since the Unix epoch.
    pub server_time_ms: u64,
    /// `min(hello.protocol_minor, core's minor)`; absent means 0, and 0 is
    /// omitted from the wire.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub accepted_minor: u64,
    /// Core features the peer may use.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
    /// Limits enforced by core for this peer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<AckLimits>,
}

/// `hello_ack.limits`: declared by core and enforced by core independently of
/// what the surface sends. Every field is optional.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AckLimits {
    /// Maximum uplink utterance, seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_listen_secs: Option<u64>,
    /// Follow-up listening window, seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up_secs: Option<u64>,
    /// Confirmation timeout, seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_timeout_secs: Option<u64>,
    /// Rate limit, messages per minute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_per_min: Option<u64>,
}

/// Both directions; [`crate::OFFLINE_MISSED_HEARTBEATS`] missed in a row mark the node offline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Heartbeat {
    /// Milliseconds since the Unix epoch.
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    pub version: Option<String>,
}

/// client → core; sent on connect and on change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InventoryReport {
    pub hostname: String,
    pub os: String,
    pub os_version: String,
    pub arch: String,
    pub user: String,
    pub cpu_cores: u32,
    pub ram_total_bytes: u64,
    pub disk_total_bytes: u64,
    pub ips: Vec<String>,
    pub tools: Vec<Tool>,
}

/// Program with args, or a shell string.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExecCommand {
    Argv {
        program: String,
        args: Vec<String>,
    },
    Shell {
        line: String,
    },
    /// A command kind from a newer minor; must be refused (`unsupported`).
    #[serde(other)]
    Unknown,
}

/// core → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecRequest {
    pub command: ExecCommand,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    /// Whether `exec.stdin` messages will follow.
    pub stdin: bool,
    pub timeout_secs: Option<u64>,
    pub max_output_bytes: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamKind {
    Stdout,
    Stderr,
    /// A value from a newer minor. Output to show, not an action: not refused.
    #[serde(other)]
    Unknown,
}

/// client → core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecStream {
    pub stream: StreamKind,
    /// Base64.
    pub chunk: String,
    pub seq: u64,
}

/// core → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecStdin {
    /// Base64.
    pub chunk: String,
    /// Close stdin after writing this chunk.
    #[serde(default, skip_serializing_if = "is_false")]
    pub eof: bool,
}

/// core → node; the node replies with `inventory.report` referencing this request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InventoryRequest {}

/// core → client; `ref` of the envelope names the running command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecCancel {}

/// client → core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecResult {
    pub exit_code: Option<i32>,
    pub signal: Option<String>,
    pub duration_ms: u64,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub timed_out: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub cancelled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsList {
    pub path: String,
}

/// core → node; request metadata for a path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsStat {
    pub path: String,
}

/// node → core; envelope `ref` names the request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsStatResult {
    pub kind: FsEntryKind,
    pub size: u64,
    /// Milliseconds since the Unix epoch, as in `FsEntry`.
    pub mtime_ms: u64,
    /// Unix permission bits, synthesized on Windows as for `FsEntry`.
    pub unix_mode: u32,
    pub readonly: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsRead {
    pub path: String,
    pub offset: u64,
    pub length: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteMode {
    Create,
    Overwrite,
    Append,
    /// A value from a newer minor; handle conservatively.
    #[serde(other)]
    Unknown,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsWrite {
    pub path: String,
    /// Base64 chunk.
    pub data: String,
    pub seq: u64,
    /// Final chunk; absent on the wire means a single, final write.
    #[serde(default = "default_true")]
    pub last: bool,
    /// Id of the first chunk, present on subsequent chunks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer: Option<String>,
    /// Unix permission bits for the file (e.g. `0o644`). `None` = platform
    /// default (the client's umask). Ignored on Windows.
    pub unix_mode: Option<u32>,
    /// Whether to create, overwrite or append.
    pub write_mode: WriteMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsMkdir {
    pub path: String,
    pub parents: bool,
    /// Unix permission bits for created directories (e.g. `0o755`). `None` =
    /// platform default (the client's umask). Ignored on Windows.
    pub unix_mode: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FsEntryKind {
    File,
    Dir,
    Symlink,
    Other,
    /// Unix domain socket. `nova-client` fills the special kinds from the
    /// file metadata (e.g. `std::os::unix::fs::FileTypeExt`); the protocol
    /// never guesses from names or extensions. Not produced on Windows.
    Socket,
    /// Named pipe (FIFO). See [`FsEntryKind::Socket`].
    Fifo,
    /// Block device. See [`FsEntryKind::Socket`].
    BlockDevice,
    /// Character device. See [`FsEntryKind::Socket`].
    CharDevice,
    /// Anything else (a value from a newer minor). In a listing it is shown
    /// as unknown; it is never a reason to refuse the listing.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsEntry {
    pub name: String,
    pub kind: FsEntryKind,
    pub size: u64,
    pub mtime_ms: u64,
    /// Unix permission bits as reported by the client. Always present; on
    /// Windows clients report a synthesized value and it carries no
    /// enforcement meaning.
    pub unix_mode: u32,
}

/// client → core; result of an fs op or one chunk of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsResult {
    /// Present for `fs.list`.
    pub entries: Option<Vec<FsEntry>>,
    /// Base64 chunk, present for `fs.read`.
    pub data: Option<String>,
    pub seq: u64,
    /// True on the final (or only) chunk.
    pub last: bool,
}

/// Another question of the same questionnaire, shown together with the pending one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FollowingQuestion {
    pub options: Vec<String>,
    pub question: QuestionInfo,
}

/// Answer to one following question.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QuestionAnswer {
    #[serde(default)]
    pub values: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
}

/// Structured question metadata accompanying option labels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct QuestionInfo {
    #[serde(default)]
    pub multi: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default)]
    pub descriptions: Vec<Option<String>>,
    #[serde(default)]
    pub checked: Vec<bool>,
    #[serde(default)]
    pub free_text: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub following: Vec<FollowingQuestion>,
}

/// Unsolicited node-to-core attention notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttentionEvent {
    pub session: String,
    pub kind: AttentionKind,
    pub title: String,
    pub cwd: String,
    /// Milliseconds since the Unix epoch.
    pub since: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<QuestionInfo>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub update_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    NeedsYou,
    Failed,
    Finished,
    Notice,
    Cleared,
}

/// Core-to-node session requests and their node-to-core results.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionList {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub state: String,
    pub since: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionListResult {
    pub sessions: Vec<SessionInfo>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionOpen {
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionOpenResult {
    pub session: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSend {
    pub session: String,
    pub message: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSendResult {
    pub accepted: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionRead {
    pub session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub seq: u64,
    pub record: Value,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionReadResult {
    pub state: String,
    pub seq: u64,
    pub records: Vec<SessionRecord>,
    pub questions: Vec<Value>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionAnswer {
    pub session: String,
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub following: Vec<QuestionAnswer>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionAnswerResult {
    pub ok: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionClose {
    pub session: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionCloseResult {
    pub ok: bool,
}

/// Begin an utterance; the envelope id identifies it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlListenStart {
    pub format: String,
    pub rate: u32,
    pub channels: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub wake: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlListenCancel { pub stream_id: u32 }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSpeakCancel { pub stream_id: u32 }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSpeakDone { pub stream_id: u32 }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlVoiceSet { pub speak: bool }
/// The envelope ref identifies the listen request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlListenAccept {
    pub stream_id: u32,
    pub codec: String,
    pub sample_rate: u32,
    pub frame_ms: u32,
    pub max_secs: u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlListenRejectReason {
    Busy, SttUnavailable, RateLimited, Muted, Unauthorized, Unsupported,
    #[serde(other)]
    Unknown,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlListenReject { pub reason: ControlListenRejectReason }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlListenEndReason {
    Limit, Cancelled, Error,
    #[serde(other)]
    Unknown,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlListenEnd { pub stream_id: u32, pub reason: ControlListenEndReason }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlTranscript {
    pub stream_id: u32,
    pub text: String,
    #[serde(rename = "final")]
    pub final_: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSpeakStart {
    pub turn_id: u64,
    pub stream_id: u32,
    pub codec: String,
    pub sample_rate: u32,
    pub text: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSpeakEnd {
    pub stream_id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A successor CA and its detached signature, both hex-encoded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrustUpdate { pub next_ca: String, pub signature: String }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustRefusal {
    Invalid,
    Storage,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrustUpdateResult {
    pub fingerprint: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<TrustRefusal>,
}

/// Renewal CSR as hex-encoded DER, and an opaque request nonce.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CertRenew { pub csr: String, pub nonce: String }

impl std::fmt::Debug for CertRenew {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CertRenew").field("csr", &"<redacted>").field("nonce", &"<redacted>").finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CertRenewReason {
    /// The authenticated identity or its certificate was revoked.
    Revoked,
    /// The CSR key does not match the enrolled key.
    KeyMismatch,
    /// The CSR could not be accepted.
    InvalidCsr,
    /// The renewal issuance limit was reached.
    RateLimited,
    /// The renewal authority is temporarily unavailable.
    Unavailable,
    /// A refusal reason introduced by a newer peer.
    #[serde(other)]
    Unknown,
}

/// Exactly one of bundle or reason is present; the envelope ref identifies the request.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CertRenewResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<CertRenewReason>,
}

impl std::fmt::Debug for CertRenewResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CertRenewResult").field("bundle", &self.bundle.as_ref().map(|_| "<redacted>")).field("reason", &self.reason).finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlFilesTargets {}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileTarget { pub id: String, pub online: bool }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlFilesTargetsResult { pub nodes: Vec<FileTarget>, pub controls: Vec<FileTarget> }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlFilesAttachmentRead { pub path: String, pub offset: u64 }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlFilesAttachmentResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSecretList {}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSecretUpsert {
    pub create: bool,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub destinations: Vec<String>,
}
impl std::fmt::Debug for ControlSecretUpsert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlSecretUpsert").field("create", &self.create).field("name", &self.name)
            .field("value", &self.value.as_ref().map(|_| "<redacted>"))
            .field("destinations", &self.destinations).finish()
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSecretDelete { pub name: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecretEntry {
    pub name: String,
    pub destinations: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_used_at: Option<i64>,
    pub used_by: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSecretResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets: Option<Vec<SecretEntry>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<SecretEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ScheduleError>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSecretChanged { pub secrets: Vec<SecretEntry> }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlMcpList {}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlMcpUpsert { pub server: Value }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlMcpId { pub id: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpSecretView {
    pub name: String,
    pub has_value: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpBind { pub path: String, pub writable: bool }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpServer {
    pub id: String, pub name: String, pub kind: String, pub description: String, pub enabled: bool,
    pub command: Option<String>, pub args: Vec<String>, pub url: Option<String>,
    pub env: Vec<McpSecretView>, pub headers: Vec<McpSecretView>, pub network: bool,
    pub binds: Vec<McpBind>, pub created_at: i64, pub updated_at: i64,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpTool { pub name: String, pub description: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlMcpResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub servers: Option<Vec<McpServer>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<McpServer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<McpTool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ScheduleError>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlMcpChanged { pub servers: Vec<McpServer> }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlEmailAccounts {}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlEmailUpsert { pub account: Value }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlEmailId { pub id: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EmailAccount {
    pub id: String, pub name: String, pub address: String,
    pub imap_host: String, pub imap_port: u32, pub imap_tls: String,
    pub smtp_host: String, pub smtp_port: u32, pub smtp_tls: String,
    pub username: String, pub has_password: bool,
    pub can_read: bool, pub can_send: bool, pub can_reply: bool,
    #[serde(default)] pub can_delete: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlEmailResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounts: Option<Vec<EmailAccount>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<EmailAccount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ScheduleError>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlEmailChanged { pub accounts: Vec<EmailAccount> }

/// Request the schedule snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlScheduleList {}

/// Create a task when `task.id` is absent, otherwise update the identified task.
/// The task object may contain partial updates, including explicit null delivery targets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlScheduleUpsert { pub task: Value }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlScheduleId { pub id: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlScheduleEnable { pub id: String, pub enabled: bool }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlScheduleRuns {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSkillsGet {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSkillsResult { pub skills: Vec<SkillInfo> }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSkillSet { pub name: String, pub enabled: bool }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSkillDelete { pub name: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VoiceTarget { Device(String), Group(String) }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceDeviceInfo { pub id: String, pub name: String, pub online: bool, pub voice: bool }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceGroup { pub id: String, pub name: String, pub devices: Vec<String> }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlVoiceDevicesGet {}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlVoiceDevicesResult { pub devices: Vec<VoiceDeviceInfo>, pub groups: Vec<VoiceGroup> }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlVoiceGroupPut {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub devices: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlVoiceGroupDelete { pub id: String }
fn null_default_voice_targets<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<VoiceTarget>, D::Error> {
    Ok(Option::<Vec<VoiceTarget>>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleDelivery {
    pub ntfy: bool,
    pub voice_device: Option<String>,
    pub conversation: bool,
    #[serde(default, deserialize_with = "null_default_voice_targets", skip_serializing_if = "Vec::is_empty")]
    pub voice_targets: Vec<VoiceTarget>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleNextRun {
    pub iso: String,
    /// Local text in the installation's time zone; the name is retained for old readers.
    pub madrid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleLastRun {
    pub status: String,
    pub delayed: bool,
    pub finished_at: Option<i64>,
    pub summary: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleTask {
    pub id: String,
    pub name: String,
    pub instruction: String,
    pub cron: String,
    pub describe_es: String,
    pub enabled: bool,
    pub deliver: ScheduleDelivery,
    pub next_run_at: Option<ScheduleNextRun>,
    pub last_run: Option<ScheduleLastRun>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleRun {
    pub id: String,
    pub due_at: i64,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub status: String,
    pub delayed: bool,
    pub output: Option<String>,
    pub error: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleError { pub code: String, pub message: String }
/// The envelope `ref` correlates the result with the request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlScheduleResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tasks: Option<Vec<ScheduleTask>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<ScheduleTask>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs: Option<Vec<ScheduleRun>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ScheduleError>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlScheduleChanged { pub tasks: Vec<ScheduleTask> }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuietKind {
    Terminal,
    Desktop,
    Phone,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuietTarget {
    All,
    Kind(QuietKind),
    Device(String),
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuietScheduleWire {
    pub id: String,
    pub name: String,
    pub days: Vec<u8>,
    pub start: String,
    pub end: String,
    pub devices: Vec<QuietTarget>,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuietManualRule {
    pub target: QuietTarget,
    pub on: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuietSkip {
    pub schedule_id: String,
    pub target: QuietTarget,
    pub until_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuietSource {
    Manual,
    Schedule,
    None,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuietState {
    pub active: bool,
    pub source: QuietSource,
    pub schedule_name: Option<String>,
    pub until_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuietSnapshot {
    pub version: u8,
    pub tz: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tz_posix: Option<String>,
    pub schedules: Vec<QuietScheduleWire>,
    pub manual: Vec<QuietManualRule>,
    pub skips: Vec<QuietSkip>,
    pub state: QuietState,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlQuietGet {}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlQuietSetManual {
    pub targets: Vec<QuietTarget>,
    pub on: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlQuietScheduleSave {
    pub schedule: QuietScheduleWire,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlQuietScheduleRemove {
    pub id: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlQuietResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<QuietSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlQuietChanged {
    pub snapshot: QuietSnapshot,
}

/// The shared visual avatar; unknown values are tolerated on receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StyleAvatar { Pablo, Gentleman, #[serde(other)] Unknown }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlStyleGet {}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlStyleSet { pub avatar: StyleAvatar }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlStyleResult { pub avatar: StyleAvatar }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlStyleChanged { pub avatar: StyleAvatar }

/// Request the installation's default location.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlLocationGet {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlLocationSet { pub location: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlLocationResult { pub location: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlLocationChanged { pub location: String }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlTimeZoneGet {}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlTimeZoneSet { pub setting: String }

macro_rules! time_zone_state {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        pub struct $name {
            pub setting: String,
            pub effective: String,
            pub source: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub server: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub location: Option<String>,
        }
    };
}
time_zone_state!(ControlTimeZoneResult);
time_zone_state!(ControlTimeZoneChanged);

/// Request the core-wide brain settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSettingsGet {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlBrainOptionsGet {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrainModelOption {
    pub provider: String,
    pub id: String,
    pub name: String,
    pub reasoning: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlBrainModel {
    pub provider: String,
    pub model: String,
    pub level: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlBrainOptionsResult {
    pub models: Vec<BrainModelOption>,
    pub current: Option<ControlBrainModel>,
    /// Missing on older peers; null means Pi's default is selected.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_selected")]
    pub selected: Option<Option<ControlBrainModel>>,
    pub levels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
}
fn deserialize_selected<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Option<ControlBrainModel>>, D::Error> {
    Option::<ControlBrainModel>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSettingsResult {
    pub persona: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSettingsSet {
    pub persona: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSettingsChanged {
    pub persona: String,
}

/// Paginated brain conversations; cursor and IDs are opaque.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlBrainList {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlBrainNew {}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlBrainSwitch {
    pub id: String,
}
/// Reply correlation uses the envelope `ref`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlBrainResult {
    pub result: Value,
}

/// Request the active conversation's public history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlConversationHistory {}

/// Snapshot of the active conversation and the latest allocated turn ID.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlConversationHistoryResult {
    pub id: String,
    pub messages: Vec<Value>,
    pub last_turn_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_turn_id: Option<u64>,
}

/// Unsolicited active-conversation change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlConversationChanged {
    pub id: String,
    pub messages: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

/// Cancel a control input identified by its envelope id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlTextCancel {
    #[serde(rename = "ref", default, skip_serializing_if = "String::is_empty")]
    pub r#ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<u64>,
}

/// Control input; the envelope id identifies the streamed conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlTextInput {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
}
#[cfg(test)]
mod control_input_attachment_tests {
    use super::ControlTextInput;
    use serde_json::json;

    #[test]
    fn attachment_ids_round_trip_and_old_inputs_remain_compatible() {
        let old = json!({"text":"hello"});
        let input: ControlTextInput = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(serde_json::to_value(input).unwrap(), old);
        let with_files = json!({"text":"hello", "attachments":["upload-1", "upload-2"]});
        let input: ControlTextInput = serde_json::from_value(with_files.clone()).unwrap();
        assert_eq!(serde_json::to_value(input).unwrap(), with_files);
    }
}
/// Optional control activity signal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlPresence {
    pub active: bool,
}

/// Unsolicited core-to-control chat stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlChatPushKind {
    Delta,
    Final,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlChatOrigin {
    Nova,
}

/// One actionable question attached to an announcement final.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushAsk {
    pub node: String,
    pub session: String,
    pub question_id: String,
    pub title: String,
    pub options: Vec<String>,
    pub attention_id: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlChatPush {
    pub chat_id: String,
    pub kind: ControlChatPushKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aborted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub origin: ControlChatOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asks: Option<Vec<PushAsk>>,
}

/// One event in the core-to-control shared turn stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlTurnEventKind {
    Queued,
    User,
    Started,
    Delta,
    Tool,
    Final,
    Error,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlTurnEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    pub turn_id: u64,
    pub origin: String,
    pub kind: ControlTurnEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aborted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlTextReplyKind {
    Delta,
    Tool,
    Final,
    Error,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlTextReply {
    #[serde(rename = "ref")]
    pub r#ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<u64>,
    pub kind: ControlTextReplyKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aborted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlAttentionList {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all: Option<bool>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlAttentionItem {
    pub id: i64,
    pub node: String,
    pub session: String,
    pub kind: String,
    pub title: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<QuestionInfo>,
    pub since: i64,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlAttentionCounts {
    pub needs_you: u64,
    pub failed: u64,
    pub finished: u64,
    pub notice: u64,
    pub attention: u64,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlAttentionListResult {
    pub items: Vec<ControlAttentionItem>,
    pub counts: ControlAttentionCounts,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlAttentionResolve {
    pub attention_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismiss: Option<bool>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlAttentionAnswer {
    pub attention_id: i64,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub following: Vec<QuestionAnswer>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlAttentionChanged {
    pub counts: ControlAttentionCounts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<ControlAttentionItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolved_ids: Vec<i64>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlSessionList {
    pub node: String,
}
macro_rules! control_session {
    ($name:ident, $inner:ty) => {
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        pub struct $name {
            pub node: String,
            #[serde(flatten)]
            pub request: $inner,
        }
    };
}
control_session!(ControlSessionOpen, SessionOpen);
control_session!(ControlSessionSend, SessionSend);
control_session!(ControlSessionRead, SessionRead);
control_session!(ControlSessionAnswer, SessionAnswer);
control_session!(ControlSessionClose, SessionClose);

/// Requests carry the confirmed desktop session identifier. Results refer to the
/// originating envelope through its `ref` field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopOpen { pub session: String, pub controller: String, pub purple_border: bool }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeDesktopCall { pub call_id: String, pub caller: String, pub op: String, pub args: Value }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeDesktopResult {
    pub call_id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopCloseReason { Done, Expired, EmergencyStop, #[serde(other)] Unknown }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopClose { pub session: String, pub reason: DesktopCloseReason }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopScreenshot { pub session: String, pub display: u32, pub max_dimension: Option<u32> }
/// PNG or JPEG image; the receiver detects the type from its first bytes.
/// Base64 data is limited to [`crate::MAX_DESKTOP_SCREENSHOT_BASE64_BYTES`] encoded bytes;
/// the complete envelope must also fit the negotiated link limit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopScreenshotResult { pub session: String, pub png: String, pub width: u32, pub height: u32, pub display: u32 }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopPointerMove { pub session: String, pub x: i32, pub y: i32 }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopButton { Left, Middle, Right, #[serde(other)] Unknown }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopPointerClick { pub session: String, pub button: DesktopButton, pub count: u32 }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopPointerScroll { pub session: String, pub x: i32, pub y: i32 }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopModifier { Shift, Control, Alt, Meta, #[serde(other)] Unknown }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopKey { pub session: String, pub key: String, pub modifiers: Vec<DesktopModifier> }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopType { pub session: String, pub text: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopLaunch { pub session: String, pub program: String, pub args: Vec<String> }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopExec { pub session: String, pub request: ExecRequest }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopExecStream { pub session: String, #[serde(flatten)] pub stream: ExecStream }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopExecResult { pub session: String, #[serde(flatten)] pub result: ExecResult }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopResult { pub session: String, pub ok: bool }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlDesktopRequest { pub request_id: u64, pub node: String, pub controller: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlDesktopAnswer { pub request_id: u64, pub accept: bool }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlDesktopStop { pub node: Option<String> }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlDesktopList {}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlDesktopPending { pub request_id: u64, pub node: String, pub controller: String, pub expires_ms: u64 }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlDesktopActive { pub node: String, pub controller: String, pub since_ms: u64, pub idle_expires_ms: u64 }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlDesktopChanged { pub pending: Vec<ControlDesktopPending>, pub active: Vec<ControlDesktopActive>, #[serde(default)] pub queue: Vec<ControlDesktopQueue> }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlDesktopQueue { pub queue_id: u64, pub node: String, pub controller: String, pub position: usize, pub since_ms: u64 }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlDesktopDequeue { pub queue_id: u64 }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    NotFound,
    NoScreen,
    Denied,
    Timeout,
    Offline,
    Unavailable,
    Invalid,
    AlreadyBound,
    Internal,
    Unsupported,
    Busy,
    RateLimited,
    Limit,
    Unauthorized,
    /// A code from a newer minor; handle conservatively.
    #[serde(other)]
    Unknown,
}

/// Both directions.
///
/// Design §6.2 lists `ref` in the `error` payload, so it is kept here. The
/// **envelope** `ref` is authoritative: routers and correlators must use it.
/// The payload `ref` is informational (it lets an error be read without its
/// envelope, e.g. in logs) and should equal the envelope `ref` when both are
/// set. They may differ only in that the payload `ref` is `None`, or when an
/// error is not an answer to one request (both `None`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorPayload {
    pub code: ErrorCode,
    pub message: String,
    #[serde(rename = "ref")]
    pub r#ref: Option<String>,
}
