//! Explicit validation of exec safety limits (design nova-control §5.1).
//!
//! Tolerant parsing silently drops a misspelled limit key, so limits are
//! validated here instead: absent/`null` = the node's default (never
//! unlimited), `0` = invalid, and the node's own ceiling always applies.

use crate::{ErrorCode, ExecRequest};

/// A node's local policy. All four values must be non-zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeLimits {
    pub default_timeout_secs: u64,
    pub max_timeout_secs: u64,
    pub default_max_output_bytes: u64,
    pub max_output_bytes: u64,
}

/// The limits to enforce for one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveLimits {
    pub timeout_secs: u64,
    pub max_output_bytes: u64,
}

/// Why limits could not be resolved. The two variants differ in blame and in
/// the wire answer: [`LimitError::Zero`] is an invalid *request* (the peer
/// sent `0`) and is answered `error: invalid` ([`ErrorCode::Invalid`]);
/// [`LimitError::ZeroPolicy`] is an invalid *local policy* (this node is
/// misconfigured) and is answered `error: internal` ([`ErrorCode::Internal`]),
/// never blamed on the peer. Use [`LimitError::code`] rather than assuming.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LimitError {
    /// The request set this limit to `0`.
    #[error("`{0}` must be greater than 0 (omit it for the node default)")]
    Zero(&'static str),
    /// The node's own policy has a zero value (a local configuration bug).
    #[error("node policy `{0}` must be greater than 0")]
    ZeroPolicy(&'static str),
}

impl LimitError {
    /// The wire error code for this failure.
    pub fn code(&self) -> ErrorCode {
        match self {
            LimitError::Zero(_) => ErrorCode::Invalid,
            LimitError::ZeroPolicy(_) => ErrorCode::Internal,
        }
    }
}

fn resolve(
    field: &'static str,
    requested: Option<u64>,
    default: u64,
    ceiling: u64,
) -> Result<u64, LimitError> {
    if requested == Some(0) {
        return Err(LimitError::Zero(field));
    }
    Ok(requested.unwrap_or(default).min(ceiling))
}

impl ExecRequest {
    /// Validate `timeout_secs` / `max_output_bytes` against the node policy and
    /// return the clamped values to enforce.
    pub fn resolve_limits(&self, policy: &NodeLimits) -> Result<EffectiveLimits, LimitError> {
        for (name, v) in [
            ("default_timeout_secs", policy.default_timeout_secs),
            ("max_timeout_secs", policy.max_timeout_secs),
            ("default_max_output_bytes", policy.default_max_output_bytes),
            ("max_output_bytes", policy.max_output_bytes),
        ] {
            if v == 0 {
                return Err(LimitError::ZeroPolicy(name));
            }
        }
        Ok(EffectiveLimits {
            timeout_secs: resolve(
                "timeout_secs",
                self.timeout_secs,
                policy.default_timeout_secs,
                policy.max_timeout_secs,
            )?,
            max_output_bytes: resolve(
                "max_output_bytes",
                self.max_output_bytes,
                policy.default_max_output_bytes,
                policy.max_output_bytes,
            )?,
        })
    }
}
