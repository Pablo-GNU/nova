pub mod action_policy;
pub mod approvals;
#[allow(dead_code)] // wired in T9a4
pub(crate) mod announcer;
pub mod attachment_retention;
pub mod attention;
pub mod attention_voice;
#[allow(dead_code)]
pub(crate) mod backup;
pub(crate) mod notice_engine;
#[cfg(test)]
mod notice_tests;
pub(crate) mod terminal_notices;
pub mod brain;
pub mod brain_jobs;
#[allow(dead_code)] // The announcer will use this state machine.
pub mod conversation;
pub mod desktop;
pub mod email_store;
pub mod file_store;
pub mod mcp_store;
pub mod mcp_sandbox;
pub mod office_preview;
pub mod provider_login;
pub mod mail;
pub mod mail_net;
pub mod mcp_probe;
pub mod pwa_auth;
pub mod pwa_cert;
pub mod pwa_device;
pub mod pwa_issue;
#[allow(dead_code)] // Pages will be connected to the PWA listener later.
pub mod pwa_pages;
pub mod quiet;
pub mod repeats;
pub mod restart;
pub mod schedule;
pub mod schedule_store;
pub mod secrets;
pub mod secret_store;
pub mod skills;
pub mod sessions;
pub mod speech;
pub(crate) mod settings;
pub mod time_zone;
#[allow(dead_code)]
pub(crate) mod turn_origin;
pub(crate) mod turns;
pub(crate) mod voice;
pub mod voice_groups;
pub mod wake_phrase;
pub(crate) mod weather;
pub mod web_auth;
pub mod web_cert;
pub mod webpush;

#[derive(Debug)]
#[allow(dead_code)] // Control is used by the forthcoming control transport.
pub enum Actor {
    Core,
    Operator,
    Mcp,
    Control(String),
}

impl Actor {
    pub fn from_operator(value: Option<&str>) -> Self {
        match value {
            Some("mcp") => Self::Mcp,
            _ => Self::Operator,
        }
    }

    pub fn as_audit(&self) -> String {
        match self {
            Self::Core => "core".into(),
            Self::Operator => "operator".into(),
            Self::Mcp => "mcp".into(),
            Self::Control(id) => format!("control:{id}"),
        }
    }
}

#[derive(Debug)]
pub struct ServiceError {
    pub code: String,
    pub message: String,
}

impl From<crate::storage::Error> for ServiceError {
    fn from(error: crate::storage::Error) -> Self {
        let code = match error {
            crate::storage::Error::NotFound { .. } => "not_found",
            crate::storage::Error::InvalidState(_) => "invalid",
            _ => "internal",
        };
        Self {
            code: code.into(),
            message: error.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Actor;

    #[tokio::test]
    async fn session_control_audit_redacts_prompt() {
        use std::{
            collections::{HashMap, HashSet},
            sync::{Arc, Mutex},
            time::Duration,
        };
        let shared = Arc::new(Mutex::new((
            crate::storage::Store::open_in_memory().unwrap(),
            HashMap::new(),
            HashMap::new(),
            HashSet::new(),
            Duration::from_secs(1),
            HashMap::new(),
            Duration::from_secs(1),
            HashMap::new(),
            tokio::sync::broadcast::channel(64).0,
            tokio::sync::mpsc::channel(256).0,
        )));
        let result = super::sessions::request(
            &shared,
            &Actor::Control("win-desktop-control".into()),
            "unknown",
            "open",
            &serde_json::json!({"cwd":"/tmp","prompt":"private prompt"}),
        )
        .await;
        assert!(result.is_err());
        let guard = shared.lock().unwrap();
        let audit = guard.0.list_audit().unwrap();
        let entry = audit
            .iter()
            .find(|entry| entry.action == "session.open")
            .unwrap();
        assert_eq!(entry.actor, "control:win-desktop-control");
        assert!(!format!("{audit:?}").contains("private prompt"));
        assert!(entry.params_json.contains("sha256"));
    }

    #[test]
    fn actor_audit_names() {
        assert_eq!(Actor::Core.as_audit(), "core");
        assert_eq!(Actor::Operator.as_audit(), "operator");
        assert_eq!(Actor::Mcp.as_audit(), "mcp");
        assert_eq!(
            Actor::Control("win-desktop-control".into()).as_audit(),
            "control:win-desktop-control"
        );
    }
}
