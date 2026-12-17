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
fn settings_json(widget: bool, autostart: Result<&str, String>) -> Value {
    let autostart = match autostart {
        Ok(state) => json!({"state": state}),
        Err(error) => json!({"error": error}),
    };
    json!({"widget": widget, "autostart": autostart})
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

pub fn get() -> Result<Value, String> {
    Ok(settings_json(super::WIDGET_ENABLED.load(std::sync::atomic::Ordering::SeqCst), autostart_get()))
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
        assert_eq!(settings_json(true, Err("error".into())), serde_json::json!({"widget": true, "autostart": {"error": "error"}}));
    }

    #[test]
    fn settings_json_uses_public_boolean_fields() {
        assert_eq!(settings_json(true, Ok("disabled")), serde_json::json!({"widget": true, "autostart": {"state": "disabled"}}));
        assert_eq!(settings_json(false, Ok("enabled")), serde_json::json!({"widget": false, "autostart": {"state": "enabled"}}));
    }
}
