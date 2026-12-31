#![forbid(unsafe_code)]
//! nova wire protocol (design §6): the JSON envelope and phase-1 message kinds.
//!
//! The envelope is `{v, id, node, type, ref, payload}`. It is transport-agnostic:
//! one JSON object per WebSocket text frame ([`encode_frame`]/[`decode_frame`]) or
//! per line on a Unix socket / stdio ([`encode_line`]/[`decode_line`]).
//! Binary data (exec chunks, file data) is base64 text carried as `String`.
//!
//! Wire compatibility is tolerant plus a minor version (design D16,
//! nova-control §5.1): unknown fields are ignored, an unknown `type` decodes to
//! [`Message::Unknown`], unknown enum values map to `Unknown` variants, and only
//! a different major `v` is rejected. Safety limits are validated explicitly
//! ([`ExecRequest::resolve_limits`]). WebSocket binary messages carry
//! [`Frame`]s (audio, blobs) via [`encode_binary_frame`]/[`decode_binary_frame`].

mod caps;
mod frame;
mod limits;
mod message;

pub use caps::*;
pub use frame::*;
pub use limits::*;
pub use message::*;

use serde::{Deserialize, Serialize};
/// JSON value used by extensible protocol payloads.
pub use serde_json::Value;

fn valid_voice_devices(devices: &[String]) -> bool {
    devices.len() <= 32 && devices.iter().enumerate().all(|(i, id)| !id.is_empty() && !devices[..i].contains(id))
}
fn valid_voice_group(name: &str, devices: &[String]) -> bool {
    (1..=40).contains(&name.trim().chars().count()) && valid_voice_devices(devices)
}
/// Whether skill-management messages require a newer negotiated minor.
pub fn skills_unsupported(message: &Message, minor: u64) -> bool {
    minor < SKILLS_MINOR && matches!(message, Message::ControlSkillsGet(_) | Message::ControlSkillsResult(_) | Message::ControlSkillSet(_) | Message::ControlSkillDelete(_))
}
fn valid_skill_name(name: &str) -> bool { !name.is_empty() && name.len() <= 64 }
/// Whether voice-target messages require a newer negotiated minor.
pub fn voice_targets_unsupported(message: &Message, minor: u64) -> bool {
    minor < VOICE_TARGETS_MINOR && matches!(message, Message::ControlVoiceDevicesGet(_) | Message::ControlVoiceDevicesResult(_) | Message::ControlVoiceGroupPut(_) | Message::ControlVoiceGroupDelete(_))
}
fn valid_voice_targets(targets: &[VoiceTarget]) -> bool {
    targets.len() <= 16 && targets.iter().enumerate().all(|(i, target)| {
        let id = match target { VoiceTarget::Device(id) | VoiceTarget::Group(id) => id };
        !id.is_empty() && !targets[..i].contains(target)
    })
}
fn valid_voice_delivery(delivery: &ScheduleDelivery) -> bool { valid_voice_targets(&delivery.voice_targets) }
/// Whether time-zone messages require a newer negotiated minor.
pub fn time_zone_unsupported(message: &Message, minor: u64) -> bool {
    minor < TIME_ZONE_MINOR && matches!(message, Message::ControlTimeZoneGet(_) | Message::ControlTimeZoneSet(_) | Message::ControlTimeZoneResult(_) | Message::ControlTimeZoneChanged(_))
}
fn valid_time_zone(name: &str) -> bool {
    (1..=64).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'+' | b'-'))
}
fn valid_time_zone_state(setting: &str, effective: &str, source: &str, server: Option<&str>, location: Option<&str>) -> bool {
    valid_time_zone(setting) && valid_time_zone(effective)
        && matches!(source, "manual" | "location" | "server" | "default")
        && server.is_none_or(valid_time_zone) && location.is_none_or(valid_time_zone)
}
fn invalid_location(location: &str) -> bool {
    location.chars().count() > 100 || location.chars().any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

fn valid_quiet_target(target: &QuietTarget) -> bool {
    match target {
        QuietTarget::All => true,
        QuietTarget::Kind(kind) => *kind != QuietKind::Unknown,
        QuietTarget::Device(id) => id.len() <= 64,
        QuietTarget::Unknown => false,
    }
}

fn valid_quiet_schedule(schedule: &QuietScheduleWire) -> bool {
    schedule.id.len() <= 64
        && (1..=60).contains(&schedule.name.chars().count())
        && schedule.devices.len() <= 50
        && schedule.devices.iter().all(valid_quiet_target)
}

fn valid_quiet_snapshot(snapshot: &QuietSnapshot) -> bool {
    snapshot.tz.len() <= 64
        && snapshot.tz_posix.as_ref().is_none_or(|value| value.len() <= 48 && value.bytes().all(|b| (0x20..=0x7e).contains(&b)))
        && snapshot.schedules.len() <= 20
        && snapshot.manual.len() <= 50
        && snapshot.skips.len() <= 100
        && snapshot.schedules.iter().all(valid_quiet_schedule)
        && snapshot.manual.iter().all(|r| valid_quiet_target(&r.target))
        && snapshot.skips.iter().all(|s| {
            s.schedule_id.len() <= 64 && valid_quiet_target(&s.target)
        })
        && snapshot.state.schedule_name.as_ref().is_none_or(|name| {
            (1..=60).contains(&name.chars().count())
        })
        && snapshot.state.source != QuietSource::Unknown
}

/// Maximum number of desktop steps in one MCP request.
pub const DESKTOP_STEPS_MAX: usize = 20;
/// Maximum duration of an individual wait in milliseconds.
pub const DESKTOP_STEPS_WAIT_MAX_MS: u64 = 2_000;
/// Maximum total wait in milliseconds.
pub const DESKTOP_STEPS_WAIT_TOTAL_MAX_MS: u64 = 10_000;
/// No new desktop step begins after this many seconds.
pub const DESKTOP_STEPS_START_LIMIT_SECS: u64 = 35;

/// Prefixes for launch outcomes where the program started but could not be verified.
pub const LAUNCH_STARTED_UNVERIFIED: &str = "application started but ";
pub const LAUNCH_OPENED_UNVERIFIED: &str = "application opened but ";
/// Whether a launch result describes an unverified, already-started application.
pub fn launch_unverified(message: &str) -> bool {
    message.starts_with(LAUNCH_STARTED_UNVERIFIED) || message.starts_with(LAUNCH_OPENED_UNVERIFIED)
}

/// Protocol version this crate speaks.
pub const PROTOCOL_VERSION: u64 = 1;

/// Highest minor version this crate speaks (wire 1.22).
/// `hello_ack.accepted_minor = min(both sides)`.
pub const PROTOCOL_MINOR: u64 = 22;
/// Minimum negotiated minor for time-zone messages.
pub const TIME_ZONE_MINOR: u64 = 22;
/// Minimum negotiated minor for skill-management messages.
pub const SKILLS_MINOR: u64 = 21;
/// Minimum negotiated minor for voice target messages.
pub const VOICE_TARGETS_MINOR: u64 = 20;
/// Minimum negotiated minor for structured questions.
pub const QUESTION_MINOR: u64 = 19;
/// Minimum negotiated minor for default location messages.
pub const LOCATION_MINOR: u64 = 18;
/// Minimum minor for trust updates.
pub const TRUST_MINOR: u64 = 17;
/// Maximum encoded successor CA length.
pub const MAX_TRUST_CA_HEX: usize = 2 * 16384;
/// Maximum encoded signature length.
pub const MAX_TRUST_SIGNATURE_HEX: usize = 2 * 8192;
/// Minimum negotiated minor for wake phrase confirmation.
pub const WAKE_CHECK_MINOR: u64 = 16;
/// Minimum negotiated minor for quiet mode messages.
pub const QUIET_MINOR: u64 = 15;
/// Minimum negotiated minor for shared avatar style messages.
pub const STYLE_MINOR: u64 = 14;
/// Minimum negotiated minor for secret control messages.
pub const SECRETS_MINOR: u64 = 13;
/// Maximum UTF-8 byte lengths and destination count in secret requests.
pub const MAX_SECRET_NAME_BYTES: usize = 64;
pub const MAX_SECRET_VALUE_BYTES: usize = 16_384;
pub const MAX_SECRET_DESTINATIONS: usize = 16;
pub const MAX_SECRET_DESTINATION_BYTES: usize = 300;
/// Minimum negotiated minor for certificate renewal.
pub const CERT_RENEW_MINOR: u64 = 12;
/// Maximum encoded CSR, nonce, and serialized bundle sizes in bytes.
pub const MAX_CERT_RENEW_CSR_BYTES: usize = 128 * 1024;
pub const MAX_CERT_RENEW_NONCE_BYTES: usize = 4096;
pub const MAX_CERT_RENEW_BUNDLE_BYTES: usize = 128 * 1024;
/// Minimum minor for brain model options and changed pushes.
pub const BRAIN_MODEL_MINOR: u64 = 11;
/// Minimum negotiated minor for voice messages.
pub const VOICE_MINOR: u64 = 9;

/// Maximum UTF-8 bytes in a brain conversation ID, cursor or title.
pub const MAX_BRAIN_FIELD_BYTES: usize = 4096;
/// Maximum number of conversations in a page.
pub const MAX_BRAIN_PAGE_ITEMS: usize = 10;
/// Maximum number of messages returned when switching conversations.
pub const MAX_BRAIN_SWITCH_MESSAGES: usize = 20;
/// Maximum UTF-8 bytes in each returned message.
pub const MAX_BRAIN_MESSAGE_BYTES: usize = 2048;

fn valid_secret_destinations(destinations: &[String]) -> bool {
    destinations.len() <= MAX_SECRET_DESTINATIONS
        && destinations.iter().all(|d| d.len() <= MAX_SECRET_DESTINATION_BYTES)
}

fn valid_secret_entry(entry: &SecretEntry) -> bool {
    entry.name.len() <= MAX_SECRET_NAME_BYTES && valid_secret_destinations(&entry.destinations)
}

fn valid_brain_model(value: &ControlBrainModel) -> bool {
    (value.provider.is_empty() && value.model.is_empty() && value.level == "off")
        || (!value.provider.is_empty() && !value.model.is_empty()
            && matches!(value.level.as_str(), "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"))
}

fn valid_brain_token(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_BRAIN_FIELD_BYTES
}

fn valid_public_messages(messages: &[Value]) -> bool {
    messages.len() <= MAX_BRAIN_SWITCH_MESSAGES && messages.iter().all(|message| {
        let Some(message) = message.as_object() else { return false; };
        message.len() == 2
            && matches!(message.get("role").and_then(Value::as_str), Some("user" | "assistant"))
            && message.get("text").and_then(Value::as_str).is_some_and(|text| text.len() <= MAX_BRAIN_MESSAGE_BYTES)
    })
}

/// Validate a typed history snapshot without widening brain result shapes.
pub fn valid_conversation_history(result: &ControlConversationHistoryResult) -> bool {
    valid_brain_token(&result.id) && valid_public_messages(&result.messages)
        && result.running_turn_id.is_none_or(|id| id > 0 && id <= result.last_turn_id)
}

/// Validate a typed conversation-change push.
pub fn valid_conversation_changed(change: &ControlConversationChanged) -> bool {
    valid_brain_token(&change.id) && valid_public_messages(&change.messages)
        && change.origin.as_deref().is_none_or(valid_brain_token)
}

/// Validate the exact public result shapes, without paths or tool metadata.
pub fn valid_brain_result(value: &Value) -> bool {
    let Some(object) = value.as_object() else { return false; };
    if object.len() == 1 {
        return object.get("id").and_then(Value::as_str).is_some_and(valid_brain_token);
    }
    if object.len() != 2 { return false; }
    if let Some(messages) = object.get("messages").and_then(Value::as_array) {
        return object.get("id").and_then(Value::as_str).is_some_and(valid_brain_token)
            && valid_public_messages(messages);
    }
    let Some(items) = object.get("items").and_then(Value::as_array) else { return false; };
    let cursor = object.get("next_cursor");
    if !cursor.is_some_and(|v| v.is_null() || v.as_str().is_some_and(valid_brain_token)) { return false; }
    items.len() <= MAX_BRAIN_PAGE_ITEMS && items.iter().all(|item| {
        let Some(item) = item.as_object() else { return false; };
        item.len() == 3
            && item.get("id").and_then(Value::as_str).is_some_and(valid_brain_token)
            && item.get("title").and_then(Value::as_str).is_some_and(|s| s.len() <= MAX_BRAIN_FIELD_BYTES)
            && item.get("updated_at").and_then(Value::as_u64).is_some()
    })
}

/// Maximum encoded PNG bytes per desktop screenshot (512 KiB, or 384 KiB
/// decoded). The complete envelope must also fit the negotiated transport cap.
pub const MAX_DESKTOP_SCREENSHOT_BASE64_BYTES: usize = 512 * 1024;

/// Maximum UTF-8 bytes in control text input.
pub const MAX_CONTROL_TEXT_BYTES: usize = 48 * 1024;

/// Maximum UTF-8 byte length of an attention detail.
pub const MAX_ATTENTION_DETAIL_BYTES: usize = 16_384;

/// Maximum number of question choices and Unicode characters per choice.
pub const MAX_ASK_OPTIONS: usize = 16;
pub const MAX_ASK_OPTION_CHARS: usize = 200;
/// Maximum asks carried in an announcement.
pub const MAX_PUSH_ASKS: usize = 8;

fn invalid_options(options: &[String]) -> bool {
    options.len() > MAX_ASK_OPTIONS
        || options
            .iter()
            .any(|option| option.chars().count() > MAX_ASK_OPTION_CHARS)
}

fn invalid_values(values: &[String]) -> bool {
    invalid_options(values) || values.iter().enumerate().any(|(i, value)| values[..i].contains(value))
}

fn invalid_question(question: &QuestionInfo, options: Option<&Vec<String>>) -> bool {
    let Some(options) = options else { return true; };
    !matches!((question.position, question.total), (None, None) | (Some(1..=16), Some(1..=16)) if question.position <= question.total)
        || question.descriptions.len() != options.len()
        || question.checked.len() != options.len()
        || question.descriptions.iter().flatten().any(|s| s.chars().count() > 500)
        || question.header.as_ref().is_some_and(|s| s.chars().count() > 80)
        || question.text.as_ref().is_some_and(|s| s.len() > MAX_ATTENTION_DETAIL_BYTES)
        || question.following.len() > 15
        || (!question.following.is_empty() && (question.position != Some(1) || question.total != Some(question.following.len() as u32 + 1)))
        || question.following.iter().any(|next| {
            next.options.is_empty() || invalid_options(&next.options)
                || !next.question.following.is_empty()
                || invalid_question(&next.question, Some(&next.options))
        })
}

fn invalid_following_answers(answers: &[QuestionAnswer]) -> bool {
    answers.len() > 15 || answers.iter().any(|answer| {
        invalid_values(&answer.values) || (answer.values.is_empty() && answer.value.is_empty())
    })
}

fn invalid_answer(answer: &SessionAnswer) -> bool {
    answer.session.is_empty()
        || invalid_following_answers(&answer.following)
        || (!answer.following.is_empty() && (answer.confirmed.is_some() || answer.cancelled.is_some() || (answer.value.is_none() && answer.values.is_none())))
        || answer.values.as_ref().is_some_and(|v| invalid_values(v))
        || usize::from(answer.confirmed.is_some())
            + usize::from(answer.value.is_some() || answer.values.is_some())
            + usize::from(answer.cancelled.is_some()) != 1
}

/// Consecutive missed heartbeats after which a node is marked offline (design §6.2/§6.3).
/// The heartbeat interval is not fixed by the design: core announces it in
/// `hello_ack.heartbeat_interval_secs`.
pub const OFFLINE_MISSED_HEARTBEATS: u32 = 3;

/// Errors from encoding or decoding envelopes.
#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    /// `v` is present but not the supported version.
    #[error("unsupported protocol version {0}")]
    UnsupportedVersion(u64),
    /// Not valid JSON, not an envelope, or a bad payload of a known `type`.
    #[error("malformed envelope: {0}")]
    Malformed(#[from] serde_json::Error),
    /// Line framing violated (embedded newline).
    #[error("framing error: {0}")]
    Framing(&'static str),
}

/// The wire envelope. `type` and `payload` come from [`Message`].
///
/// Unknown fields are ignored by [`decode_frame`]/[`decode_line`]. Those two
/// are the only way to decode: `Envelope` and [`Message`] deliberately do not
/// implement `Deserialize`, so serde cannot bypass the duplicate-key check
/// (a repeated key at the envelope or payload top level is `Malformed`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Envelope {
    /// Protocol version.
    pub v: u64,
    /// Unique message id (ULID), generated by the sender.
    pub id: String,
    /// Target node path (core→client) or origin node (client→core).
    pub node: String,
    /// Id of the request this message answers or streams for.
    #[serde(rename = "ref")]
    pub r#ref: Option<String>,
    /// Payload fields the receiver must understand, else it answers
    /// `error: unsupported` and does nothing (see [`Envelope::unsupported_crit`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crit: Option<Vec<String>>,
    /// `type` + `payload`.
    #[serde(flatten)]
    pub message: Message,
}

impl Envelope {
    /// Build an envelope at the current [`PROTOCOL_VERSION`].
    pub fn new(
        id: impl Into<String>,
        node: impl Into<String>,
        r#ref: Option<String>,
        message: Message,
    ) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            id: id.into(),
            node: node.into(),
            r#ref,
            crit: None,
            message,
        }
    }

    /// The `crit` names this receiver does not understand, in order. Non-empty
    /// means the receiver must answer `error: unsupported` and not act on the
    /// message. For an unknown `type` every `crit` name is unsupported.
    pub fn unsupported_crit(&self) -> Vec<String> {
        let known = self.message.understood_fields();
        self.crit
            .iter()
            .flatten()
            .filter(|n| !known.contains(&n.as_str()))
            .cloned()
            .collect()
    }
}

impl Envelope {
    /// The single fail-closed gate: `Some(ErrorCode::Unsupported)` when this
    /// receiver must answer `error: unsupported` and do nothing else.
    ///
    /// Refused: a non-empty [`Envelope::unsupported_crit`] (except on an
    /// `error` message, which is never refused); a
    /// [`Message::Unknown`]; and any behavior-changing nested `Unknown` value
    /// ([`ExecCommand::Unknown`] and [`WriteMode::Unknown`]).
    /// [`StreamKind::Unknown`] (in `exec.stream`) and [`FsEntryKind::Unknown`]
    /// (in an `fs.result` listing) are display-only, drive no action and are
    /// **not** refused: consumers show them as unknown.
    /// An `error` message is never refused, whatever its `crit` or
    /// [`ErrorCode::Unknown`]: it only reports a failure and dropping it would
    /// hide that failure.
    ///
    /// **Dispatchers (core T4, client T6) must call this before acting on any
    /// received envelope**, including before [`ExecRequest::resolve_limits`].
    /// Tolerant decoding alone never makes a message safe to execute.
    pub fn refusal(&self) -> Option<ErrorCode> {
        // An `error` only reports a failure; refusing it (even with unknown
        // `crit`) would hide that failure and invite `error` ping-pong.
        let is_error = matches!(self.message, Message::Error(_));
        if !is_error && !self.unsupported_crit().is_empty() {
            return Some(ErrorCode::Unsupported);
        }
        let invalid = match &self.message {
            Message::ControlSkillsGet(r) => r.name.as_ref().is_some_and(|n| !valid_skill_name(n)),
            Message::ControlSkillSet(r) => !valid_skill_name(&r.name),
            Message::ControlSkillDelete(r) => !valid_skill_name(&r.name),
            Message::ControlSkillsResult(r) => r.skills.len() > 50 || r.skills.iter().any(|s| !valid_skill_name(&s.name) || s.description.len() > 4096 || s.instructions.as_ref().is_some_and(|i| i.len() > 8192)),
            Message::ControlVoiceGroupPut(r) => r.id.as_ref().is_some_and(String::is_empty) || !valid_voice_group(&r.name, &r.devices),
            Message::ControlVoiceGroupDelete(r) => r.id.is_empty(),
            Message::ControlVoiceDevicesResult(r) => r.groups.len() > 32 || r.groups.iter().any(|g| g.id.is_empty() || !valid_voice_group(&g.name, &g.devices)),
            Message::ControlScheduleUpsert(r) => r.task.get("deliver").and_then(|d| d.get("voice_targets")).is_some_and(|targets| !targets.is_null() && serde_json::from_value::<Vec<VoiceTarget>>(targets.clone()).map_or(true, |v| !valid_voice_targets(&v))),
            Message::ControlScheduleResult(r) => r.task.as_ref().is_some_and(|t| !valid_voice_delivery(&t.deliver)) || r.tasks.as_ref().is_some_and(|ts| ts.iter().any(|t| !valid_voice_delivery(&t.deliver))),
            Message::ControlScheduleChanged(r) => r.tasks.iter().any(|t| !valid_voice_delivery(&t.deliver)),
            Message::ControlSecretUpsert(r) => r.name.len() > MAX_SECRET_NAME_BYTES
                || r.value.as_ref().is_some_and(|v| v.len() > MAX_SECRET_VALUE_BYTES)
                || !valid_secret_destinations(&r.destinations),
            Message::ControlSecretDelete(r) => r.name.len() > MAX_SECRET_NAME_BYTES,
            Message::ControlSecretResult(r) => r.secret.as_ref().is_some_and(|s| !valid_secret_entry(s))
                || r.secrets.as_ref().is_some_and(|ss| ss.iter().any(|s| !valid_secret_entry(s))),
            Message::ControlSecretChanged(r) => r.secrets.iter().any(|s| !valid_secret_entry(s)),
            Message::CertRenew(r) => r.csr.is_empty() || r.csr.len() > MAX_CERT_RENEW_CSR_BYTES || r.csr.len() % 2 != 0 || !r.csr.bytes().all(|b| b.is_ascii_hexdigit()) || r.nonce.is_empty() || r.nonce.len() > MAX_CERT_RENEW_NONCE_BYTES,
            Message::CertRenewResult(r) => r.bundle.as_ref().is_some_and(|b| b.is_empty() || b.len() > MAX_CERT_RENEW_BUNDLE_BYTES) || r.bundle.is_some() == r.reason.is_some(),
            Message::TrustUpdate(r) => {
                let invalid = |s: &str, max| s.is_empty() || s.len() > max || s.len() % 2 != 0
                    || !s.bytes().all(|b| b.is_ascii_hexdigit());
                invalid(&r.next_ca, MAX_TRUST_CA_HEX)
                    || invalid(&r.signature, MAX_TRUST_SIGNATURE_HEX)
            }
            Message::TrustUpdateResult(r) => r.fingerprint.len() != 96
                || !r.fingerprint.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            Message::ControlListenStart(r) => r.format != "pcm16" || !(8000..=48000).contains(&r.rate) || r.channels != 1,
            Message::ControlListenAccept(r) => r.codec != "pcm16" || !(8000..=48000).contains(&r.sample_rate),
            Message::ControlListenReject(r) => r.reason == ControlListenRejectReason::Unknown,
            Message::ControlListenEnd(r) => r.reason == ControlListenEndReason::Unknown,
            Message::ControlTranscript(r) => r.text.len() > MAX_CONTROL_TEXT_BYTES,
            Message::ControlSpeakStart(r) => r.codec != "pcm16" || !(8000..=48000).contains(&r.sample_rate) || r.text.len() > MAX_CONTROL_TEXT_BYTES,
            Message::ControlBrainModelSet(r) | Message::ControlBrainModelResult(r) | Message::ControlBrainModelChanged(r) => !valid_brain_model(r),
            Message::ControlBrainOptionsResult(r) => r.current.as_ref().is_some_and(|c| !valid_brain_model(c))
                || r.selected.as_ref().and_then(Option::as_ref).is_some_and(|c| c.provider.is_empty() || c.model.is_empty() || !valid_brain_model(c))
                || r.models.iter().any(|m| m.provider.is_empty() || m.id.is_empty())
                || r.levels.iter().any(|level| !matches!(level.as_str(), "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max")),
            Message::ControlQuietSetManual(r) => {
                r.targets.len() > 50 || r.targets.iter().any(|t| !valid_quiet_target(t))
            }
            Message::ControlQuietScheduleSave(r) => !valid_quiet_schedule(&r.schedule),
            Message::ControlQuietScheduleRemove(r) => r.id.len() > 64,
            Message::ControlQuietResult(r) => {
                r.snapshot.as_ref().is_some_and(|s| !valid_quiet_snapshot(s))
            }
            Message::ControlQuietChanged(r) => !valid_quiet_snapshot(&r.snapshot),
            Message::ControlStyleSet(r) => r.avatar == StyleAvatar::Unknown,
            Message::ControlLocationSet(r) => invalid_location(&r.location),
            Message::ControlLocationResult(r) => invalid_location(&r.location),
            Message::ControlLocationChanged(r) => invalid_location(&r.location),
            Message::ControlTimeZoneSet(r) => !valid_time_zone(&r.setting),
            Message::ControlTimeZoneResult(r) => !valid_time_zone_state(&r.setting, &r.effective, &r.source, r.server.as_deref(), r.location.as_deref()),
            Message::ControlTimeZoneChanged(r) => !valid_time_zone_state(&r.setting, &r.effective, &r.source, r.server.as_deref(), r.location.as_deref()),
            Message::ControlSettingsSet(r) => !matches!(r.persona.as_str(), "gentleman" | "neutral"),
            Message::ControlSettingsResult(r) => !matches!(r.persona.as_str(), "gentleman" | "neutral"),
            Message::ControlSettingsChanged(r) => !matches!(r.persona.as_str(), "gentleman" | "neutral"),
            Message::ControlBrainList(r) => r.cursor.as_deref().is_some_and(|s| !valid_brain_token(s)),
            Message::ControlBrainSwitch(r) => !valid_brain_token(&r.id),
            Message::ControlBrainResult(r) => !valid_brain_result(&r.result),
            Message::ControlConversationHistoryResult(r) => !valid_conversation_history(r),
            Message::ControlConversationChanged(r) => !valid_conversation_changed(r),
            Message::ControlTextCancel(r) => r.r#ref.is_empty() && r.turn_id.is_none(),
            Message::ControlTextInput(r) => {
                r.text.is_empty()
                    || r.text.len() > MAX_CONTROL_TEXT_BYTES
                    || r.timeout_secs.is_some_and(|n| !(1..=1800).contains(&n))
            }
            Message::ControlSessionList(r) => r.node.is_empty(),
            Message::ControlSessionOpen(r) => r.node.is_empty() || r.request.cwd.is_empty(),
            Message::ControlSessionSend(r) => r.node.is_empty() || r.request.session.is_empty(),
            Message::ControlSessionRead(r) => r.node.is_empty() || r.request.session.is_empty(),
            Message::ControlSessionClose(r) => r.node.is_empty() || r.request.session.is_empty(),
            Message::ControlSessionAnswer(r) => {
                r.node.is_empty() || invalid_answer(&r.request)
            }
            Message::ControlSessionReadResult(r) => {
                r.records.iter().any(|r| !r.record.is_object())
                    || r.questions.iter().any(|q| !q.is_object())
            }
            Message::AttentionEvent(r) => {
                (r.update_only && !matches!(r.kind, AttentionKind::NeedsYou | AttentionKind::Finished | AttentionKind::Failed))
                    || r.session.is_empty()
                    || r.options
                        .as_ref()
                        .is_some_and(|options| invalid_options(options))
                    || r.question.as_ref().is_some_and(|q| invalid_question(q, r.options.as_ref()))
                    || r.detail
                        .as_ref()
                        .is_some_and(|s| s.len() > MAX_ATTENTION_DETAIL_BYTES)
            }
            Message::ControlAttentionAnswer(r) => r.values.as_ref().is_some_and(|v| invalid_values(v)) || invalid_following_answers(&r.following),
            Message::ControlAttentionListResult(r) => r.items.iter().any(|item| item.options.as_ref().is_some_and(|o| invalid_options(o)) || item.question.as_ref().is_some_and(|q| invalid_question(q, item.options.as_ref()))),
            Message::ControlAttentionChanged(r) => r.item.as_ref().is_some_and(|item| item.options.as_ref().is_some_and(|o| invalid_options(o)) || item.question.as_ref().is_some_and(|q| invalid_question(q, item.options.as_ref()))),
            Message::ControlChatPush(r) => r.asks.as_ref().is_some_and(|asks| {
                r.kind != ControlChatPushKind::Final
                    || asks.len() > MAX_PUSH_ASKS
                    || asks.iter().any(|ask| invalid_options(&ask.options))
            }),
            Message::NodeDesktopCall(r) => r.call_id.is_empty() || r.caller.is_empty() || !matches!(r.op.as_str(), "open" | "wait" | "act" | "close" | "dequeue" | "nodes") || !r.args.is_object(),
            Message::NodeDesktopResult(r) => r.call_id.is_empty() || if r.ok { r.result.is_none() || r.error.is_some() } else { r.error.is_none() || r.result.is_some() } || r.result.as_ref().and_then(|v| v.get("png")).and_then(Value::as_str).is_some_and(|png| png.len() > MAX_DESKTOP_SCREENSHOT_BASE64_BYTES),
            Message::DesktopOpen(r) => r.session.is_empty() || r.controller.is_empty() || !r.purple_border,
            Message::DesktopClose(r) => r.session.is_empty(),
            Message::DesktopScreenshot(r) => r.session.is_empty() || r.max_dimension == Some(0),
            Message::DesktopScreenshotResult(r) => r.session.is_empty() || r.png.len() > MAX_DESKTOP_SCREENSHOT_BASE64_BYTES || r.width == 0 || r.height == 0,
            Message::DesktopPointerMove(r) => r.session.is_empty(),
            Message::DesktopPointerClick(r) => r.session.is_empty() || r.count == 0,
            Message::DesktopPointerScroll(r) => r.session.is_empty(),
            Message::DesktopKey(r) => r.session.is_empty() || r.key.is_empty(),
            Message::DesktopType(r) => r.session.is_empty(),
            Message::DesktopLaunch(r) => r.session.is_empty() || r.program.is_empty(),
            Message::DesktopExec(r) => r.session.is_empty(),
            Message::DesktopExecStream(r) => r.session.is_empty(),
            Message::DesktopExecResult(r) => r.session.is_empty(),
            Message::DesktopResult(r) => r.session.is_empty(),
            Message::ControlDesktopRequest(r) => r.request_id == 0 || r.node.is_empty() || r.controller.is_empty(),
            Message::ControlDesktopAnswer(r) => r.request_id == 0,
            Message::ControlDesktopStop(r) => r.node.as_ref().is_some_and(String::is_empty),
            Message::ControlDesktopChanged(r) => r.pending.iter().any(|p| p.request_id == 0 || p.node.is_empty() || p.controller.is_empty()) || r.active.iter().any(|a| a.node.is_empty() || a.controller.is_empty()),
            Message::SessionOpen(r) => r.cwd.is_empty(),
            Message::SessionSend(r) => r.session.is_empty(),
            Message::SessionRead(r) => r.session.is_empty(),
            Message::SessionClose(r) => r.session.is_empty(),
            Message::SessionAnswer(r) | Message::SessionAnswerVerified(r) => {
                invalid_answer(r)
            }
            Message::SessionReadResult(r) => {
                r.records.iter().any(|r| !r.record.is_object())
                    || r.questions.iter().any(|q| !q.is_object())
            }
            _ => false,
        };
        if invalid {
            return Some(ErrorCode::Invalid);
        }
        let unknown = match &self.message {
            Message::Unknown(_) => true,
            Message::ExecRequest(r) => matches!(r.command, ExecCommand::Unknown),
            Message::DesktopExec(r) => matches!(r.request.command, ExecCommand::Unknown),
            Message::DesktopClose(r) => r.reason == DesktopCloseReason::Unknown,
            Message::DesktopPointerClick(r) => r.button == DesktopButton::Unknown,
            Message::DesktopKey(r) => r.modifiers.contains(&DesktopModifier::Unknown),
            Message::FsWrite(w) => w.write_mode == WriteMode::Unknown,
            // Display-only unknowns (`StreamKind::Unknown` in `exec.stream`,
            // `FsEntryKind::Unknown` in an `fs.result` listing) drive no
            // action: they are shown as unknown, not refused.
            _ => false,
        };
        unknown.then_some(ErrorCode::Unsupported)
    }
}

/// Private wire shape; the only `Deserialize` route to an [`Envelope`].
#[derive(Deserialize)]
struct RawEnvelope {
    v: u64,
    id: String,
    node: String,
    #[serde(rename = "ref", default)]
    r#ref: Option<String>,
    #[serde(default)]
    crit: Option<Vec<String>>,
    #[serde(rename = "type")]
    type_name: String,
    #[serde(default)]
    payload: Value,
}

/// Encode as a single-line JSON object (no newline). Use as a WebSocket text frame.
pub fn encode_frame(env: &Envelope) -> Result<String, ProtoError> {
    // serde_json compact output escapes control characters, so no raw newlines.
    Ok(serde_json::to_string(env)?)
}

fn custom(msg: impl std::fmt::Display) -> ProtoError {
    ProtoError::Malformed(<serde_json::Error as serde::de::Error>::custom(msg))
}

/// Decode one JSON object, checking the version before the rest of the shape.
///
/// A key repeated at the envelope top level or the payload top level is
/// [`ProtoError::Malformed`] (it would otherwise silently take the last value).
pub fn decode_frame(s: &str) -> Result<Envelope, ProtoError> {
    reject_duplicate_keys(s)?;
    let value: Value = serde_json::from_str(s)?;
    let obj = value
        .as_object()
        .ok_or_else(|| custom("envelope must be a JSON object"))?;
    let v = obj.get("v").and_then(Value::as_u64);
    if let Some(v) = v {
        if v != PROTOCOL_VERSION {
            return Err(ProtoError::UnsupportedVersion(v));
        }
    }
    let raw: RawEnvelope = serde_json::from_value(value)?;
    Ok(Envelope {
        v: raw.v,
        id: raw.id,
        node: raw.node,
        r#ref: raw.r#ref,
        crit: raw.crit,
        message: Message::from_parts(raw.type_name, raw.payload)?,
    })
}

/// `serde_json::Value` keeps the last of a repeated key, so scan the raw text
/// and reject a key repeated at the envelope top level or in the payload's top
/// level (nested objects are not checked).
fn reject_duplicate_keys(s: &str) -> Result<(), ProtoError> {
    use serde::de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor};
    use std::collections::HashSet;
    use std::fmt;

    /// Fails on a repeated key when the value is an object; any other shape is fine.
    struct Payload;
    impl<'de> Deserialize<'de> for Payload {
        fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = Payload;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("any JSON value")
                }
                fn visit_map<A: MapAccess<'de>>(self, m: A) -> Result<Payload, A::Error> {
                    no_duplicates(m, "payload")?;
                    Ok(Payload)
                }
                fn visit_seq<A: SeqAccess<'de>>(self, mut q: A) -> Result<Payload, A::Error> {
                    while q.next_element::<IgnoredAny>()?.is_some() {}
                    Ok(Payload)
                }
                fn visit_bool<E: de::Error>(self, _: bool) -> Result<Payload, E> {
                    Ok(Payload)
                }
                fn visit_i64<E: de::Error>(self, _: i64) -> Result<Payload, E> {
                    Ok(Payload)
                }
                fn visit_u64<E: de::Error>(self, _: u64) -> Result<Payload, E> {
                    Ok(Payload)
                }
                fn visit_f64<E: de::Error>(self, _: f64) -> Result<Payload, E> {
                    Ok(Payload)
                }
                fn visit_str<E: de::Error>(self, _: &str) -> Result<Payload, E> {
                    Ok(Payload)
                }
                fn visit_unit<E: de::Error>(self) -> Result<Payload, E> {
                    Ok(Payload)
                }
            }
            de.deserialize_any(V)
        }
    }

    /// Walk an object; error on the first repeated key. `payload` values get the
    /// same check one level down.
    fn no_duplicates<'de, A: MapAccess<'de>>(mut m: A, what: &str) -> Result<(), A::Error> {
        let mut seen = HashSet::new();
        while let Some(k) = m.next_key::<String>()? {
            if what == "envelope" && k == "payload" {
                m.next_value::<Payload>()?;
            } else {
                m.next_value::<IgnoredAny>()?;
            }
            if !seen.insert(k.clone()) {
                return Err(de::Error::custom(format!("duplicate key `{k}` in {what}")));
            }
        }
        Ok(())
    }

    struct Top;
    impl<'de> Deserialize<'de> for Top {
        fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = Top;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("an envelope object")
                }
                fn visit_map<A: MapAccess<'de>>(self, m: A) -> Result<Top, A::Error> {
                    no_duplicates(m, "envelope")?;
                    Ok(Top)
                }
            }
            de.deserialize_map(V)
        }
    }

    serde_json::from_str::<Top>(s)?;
    Ok(())
}

/// Encode as one newline-terminated line (Unix socket, stdio).
pub fn encode_line(env: &Envelope) -> Result<String, ProtoError> {
    let mut s = encode_frame(env)?;
    s.push('\n');
    Ok(s)
}

/// Decode one line; an optional trailing `\n` or `\r\n` is accepted; any other `\n` or `\r` (including a lone trailing `\r`) is rejected.
pub fn decode_line(s: &str) -> Result<Envelope, ProtoError> {
    // A `\r` is only a terminator as part of `\r\n`; a lone trailing `\r` is rejected below.
    let body = match s.strip_suffix('\n') {
        Some(b) => b.strip_suffix('\r').unwrap_or(b),
        None => s,
    };
    if body.contains('\n') || body.contains('\r') {
        return Err(ProtoError::Framing("embedded newline"));
    }
    decode_frame(body)
}
