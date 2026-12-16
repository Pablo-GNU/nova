use nova_control_core::Status;
use serde::Deserialize;
use std::{net::SocketAddr, path::Path};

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
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([0, 0, 0, 0], 7447)),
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
