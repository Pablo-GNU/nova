//! Roles and `hello` capabilities (design nova-control §4, §5.3).
//!
//! Capabilities describe I/O only and never grant authority; authority is the
//! certificate role. Every field is optional/defaulted and unknown fields are
//! ignored, so a newer peer's capabilities still decode.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Authority of a connection. It is only ever taken from the verified
/// certificate (or from local storage that recorded it), and **never from a
/// message a peer sent**: no wire message carries a role, and `hello.app` is
/// informational. The `Deserialize` impl exists for storage/config, not for
/// peer input. Unlike the wire enums it has no `Unknown` fallback: an unknown
/// role must fail closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// A `nova-client` machine (exec/fs target).
    Node,
    /// A `nova-control` surface.
    Control,
}

impl Role {
    /// The stable name (`node`, `control`) used in storage and logs. It is not
    /// a wire field: a role is never read from a peer message.
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Node => "node",
            Role::Control => "control",
        }
    }
}

/// Audio input description. Codecs are strings so unknown codecs stay tolerated.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioIn {
    #[serde(default)]
    pub codecs: Vec<String>,
    #[serde(default)]
    pub sample_rates: Vec<u32>,
    #[serde(default)]
    pub channels: u8,
    #[serde(default)]
    pub frame_ms: Vec<u32>,
}

/// Audio output description.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioOut {
    #[serde(default)]
    pub codecs: Vec<String>,
    #[serde(default)]
    pub sample_rates: Vec<u32>,
    #[serde(default)]
    pub channels: u8,
}

/// Display description.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Screen {
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub fps_max: u32,
}

/// Local wake-word detection.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WakeWord {
    #[serde(default)]
    pub local: bool,
    #[serde(default)]
    pub phrases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// An avatar package already installed on the surface.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InstalledAvatar {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub variant: String,
    #[serde(default)]
    pub sha256: String,
}

/// Avatar support.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AvatarCaps {
    #[serde(default)]
    pub formats: Vec<String>,
    #[serde(default)]
    pub storage_bytes: u64,
    #[serde(default)]
    pub installed: Vec<InstalledAvatar>,
}

/// Size limits a surface declares for itself.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CapabilityLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_envelope_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_frame_bytes: Option<u64>,
}

/// `hello.capabilities`. `None` (absent or `null`) means "not supported".
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Capabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_in: Option<AudioIn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_out: Option<AudioOut>,
    #[serde(default)]
    pub text_in: bool,
    #[serde(default)]
    pub text_out: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<Screen>,
    /// LED description; its shape is not defined by the design, so it is opaque.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leds: Option<Value>,
    #[serde(default)]
    pub button: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_word: Option<WakeWord>,
    #[serde(default)]
    pub follow_up: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<AvatarCaps>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<CapabilityLimits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}
