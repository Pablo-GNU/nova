use serde_json::{json, Value};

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
fn settings_json(widget: bool, voice: bool, autostart: Result<&str, String>) -> Value {
    let autostart = match autostart {
        Ok(state) => json!({"state": state}),
        Err(error) => json!({"error": error}),
    };
    json!({"widget": widget, "voice": voice, "autostart": autostart})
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

fn load_voice_in(dir: &std::path::Path) -> bool {
    std::fs::read_to_string(dir.join("voice.json")).ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("speak").and_then(Value::as_bool)).unwrap_or(false)
}
fn save_voice_in(dir: &std::path::Path, enabled: bool) -> std::io::Result<()> {
    super::save_json_in(dir, "voice.json", &json!({"speak": enabled}).to_string())
}
pub fn voice() -> Result<bool, String> { Ok(load_voice_in(&super::bridge::state_dir()?)) }
pub fn set_voice(enabled: bool) -> Result<(), String> {
    save_voice_in(&super::bridge::state_dir()?, enabled).map_err(|e| e.to_string())
}
pub fn get() -> Result<Value, String> {
    Ok(settings_json(super::WIDGET_ENABLED.load(std::sync::atomic::Ordering::SeqCst), voice()?, autostart_get()))
}
pub fn set_autostart(enabled: bool) -> Result<(), String> { autostart_set(enabled) }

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

    #[test]
    fn voice_persistence_defaults_off_and_round_trips() {
        let dir = std::env::temp_dir().join(format!("nova-voice-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!load_voice_in(&dir));
        std::fs::write(dir.join("voice.json"), "not json").unwrap();
        assert!(!load_voice_in(&dir));
        std::fs::write(dir.join("voice.json"), r#"{"speak":"true"}"#).unwrap();
        assert!(!load_voice_in(&dir));
        save_voice_in(&dir, true).unwrap();
        assert!(load_voice_in(&dir));
        save_voice_in(&dir, false).unwrap();
        assert!(!load_voice_in(&dir));
        std::fs::remove_file(dir.join("voice.json")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn settings_json_uses_public_boolean_fields() {
        assert_eq!(settings_json(true, true, Ok("disabled")), serde_json::json!({"widget": true, "voice": true, "autostart": {"state": "disabled"}}));
        assert_eq!(settings_json(false, false, Ok("enabled")), serde_json::json!({"widget": false, "voice": false, "autostart": {"state": "enabled"}}));
    }
}
