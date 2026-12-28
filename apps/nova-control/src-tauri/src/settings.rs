fn format_registry_value(exe: &str) -> String { format!("\"{exe}\"") }
fn registry_value_matches(value: &str, exe: &str) -> bool {
    value.strip_prefix('"').and_then(|v| v.strip_suffix('"'))
        .is_some_and(|path| path.eq_ignore_ascii_case(exe))
}
fn autostart_state(value: Option<&str>, exe: &str) -> &'static str {
    match value {
        None => "disabled",
        Some(value) if registry_value_matches(value, exe) => "enabled",
        Some(_) => "mismatch",
    }
}
#[cfg(windows)]
fn executable() -> Result<String, String> {
    std::env::current_exe().map_err(|_| "No se pudo localizar Nova para el inicio automático.".to_string())?
        .into_os_string().into_string().map_err(|_| "La ruta de Nova no es válida para el inicio automático.".to_string())
}
#[cfg(windows)]
fn autostart_get() -> Result<&'static str, String> {
    use winreg::{enums::*, RegKey};
    let run = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(r"Software\Microsoft\Windows\CurrentVersion\Run", KEY_READ)
        .map_err(|_| "No se pudo leer el inicio automático de Windows.".to_string())?;
    let value: String = match run.get_value("Nova") {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok("disabled"),
        Err(_) => return Err("No se pudo leer el inicio automático de Windows.".into()),
    };
    Ok(autostart_state(Some(&value), &executable()?))
}
#[cfg(windows)]
fn autostart_set(enabled: bool) -> Result<(), String> {
    use winreg::{enums::*, RegKey};
    let run = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(r"Software\Microsoft\Windows\CurrentVersion\Run", KEY_SET_VALUE)
        .map_err(|_| "No se pudo guardar el inicio automático de Windows.".to_string())?;
    let result = if enabled { run.set_value("Nova", &format_registry_value(&executable()?)) } else {
        match run.delete_value("Nova") { Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()), result => result }
    };
    result.map_err(|_| "No se pudo guardar el inicio automático de Windows.".to_string())
}
#[cfg(not(windows))]
fn autostart_get() -> Result<&'static str, String> { Err("El inicio automático solo está disponible en Windows.".into()) }
#[cfg(not(windows))]
fn autostart_set(_: bool) -> Result<(), String> { Err("El inicio automático solo está disponible en Windows.".into()) }

pub use nova_control_bridge::settings::{
    rejection_notice, sync_result, DeviceKind, VoiceSettings, DEFAULT_DEVICE,
};
#[cfg(test)]
use nova_control_bridge::settings::settings_json;

pub fn voice_settings() -> Result<VoiceSettings, String> {
    nova_control_bridge::settings::voice_settings(&super::bridge::state_dir()?)
}
pub fn voice() -> Result<bool, String> { Ok(voice_settings()?.speak) }
pub fn set_voice(enabled: bool) -> Result<(), String> {
    nova_control_bridge::settings::set_voice(&super::bridge::state_dir()?, enabled)
}
pub fn set_voice_device(kind: DeviceKind, name: Option<String>) -> Result<(), String> {
    nova_control_bridge::settings::set_voice_device(&super::bridge::state_dir()?, kind, name)
}
pub fn get() -> Result<serde_json::Value, String> {
    let dir = super::bridge::state_dir();
    Ok(nova_control_bridge::settings::get(
        dir.as_deref().map_err(Clone::clone),
        super::WIDGET_ENABLED.load(std::sync::atomic::Ordering::SeqCst),
        autostart_get(),
        cfg!(mobile),
    ))
}
pub fn set_autostart(enabled: bool) -> Result<(), String> { autostart_set(enabled) }
pub fn core_alternative() -> Result<Option<String>, String> {
    nova_control_bridge::settings::core_alternative(&super::bridge::state_dir()?)
}
pub fn set_core_alternative(address: String) -> Result<(), String> {
    nova_control_bridge::settings::set_core_alternative(&super::bridge::state_dir()?, address)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_command_requires_exact_quoted_executable() {
        let exe = r"C:\Program Files\Nova\nova-control.exe";
        let value = format_registry_value(exe);
        assert_eq!(value, format!("\"{exe}\""));
        assert!(registry_value_matches(&value, exe));
        assert!(!registry_value_matches(exe, exe));
        assert!(!registry_value_matches(&format!("{value} --other"), exe));
        assert!(!registry_value_matches("\"C:\\other.exe\"", exe));
    }

    #[test]
    fn mismatch_and_read_failure_are_distinct() {
        assert_eq!(autostart_state(Some("\"C:\\other.exe\""), "C:\\Nova.exe"), "mismatch");
        assert_eq!(settings_json(true, false, Err("error".into())), serde_json::json!({"widget": true, "voice": false, "autostart": {"error": "error"}}));
    }

}
