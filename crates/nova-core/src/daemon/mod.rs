pub mod init;
pub mod server_cert;
#[cfg(unix)]
mod backup_job;
#[cfg(unix)]
pub(crate) mod web_backups;
mod cert_renew;
mod ca_preparation;
mod ca_switch;
#[cfg(unix)]
pub(crate) mod ca_retire;
pub(crate) mod trust;
mod voice_ops;
mod skill_ops;
mod file_ops;
mod file_targets;
mod attachment_read;
#[cfg(unix)]
mod desktop_ops;
pub mod operator;
pub mod serve;
pub mod scheduler;
pub mod schedule_ops;
pub mod email_ops;
pub mod mcp_ops;
pub mod secret_ops;
pub mod secret_proposals;
pub mod skill_proposals;
#[cfg(unix)]
mod mcp_relay;
mod mcp_proxy;
pub mod web;
pub mod pwa;
#[cfg(unix)]
pub(crate) mod web_providers;
mod http_request;
pub(crate) mod pending_actions;
pub(crate) mod quiet_ops;
pub(crate) mod time_zone_ops;

pub(crate) fn is_chunked(write: &nova_proto::FsWrite) -> bool {
    !write.last || write.transfer.is_some()
}

/// Default state directory shared by core and its local operator client.
pub fn default_state_dir() -> Option<std::path::PathBuf> {
    let xdg = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute());
    xdg.or_else(|| {
        std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state"))
    })
    .map(|p| p.join("nova-core"))
}
