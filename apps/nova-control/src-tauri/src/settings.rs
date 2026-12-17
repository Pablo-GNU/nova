use serde_json::{json, Value};

fn format_registry_value(exe: &str) -> String { format!("\"{exe}\"") }
fn registry_value_matches(value: &str, exe: &str) -> bool {
    value.strip_prefix('"').and_then(|v| v.strip_suffix('"'))
        .is_some_and(|path| path.eq_ignore_ascii_case(exe))
}
fn settings_json(widget: bool, autostart: bool) -> Value {
    json!({"widget": widget, "autostart": autostart})
}

#[cfg(windows)]
fn executable() -> Result<String, String> {
    std::env::current_exe().map_err(|_| "No se pudo localizar Nova para el inicio automático.".to_string())?
        .into_os_string().into_string().map_err(|_| "La ruta de Nova no es válida para el inicio automático.".to_string())
}
#[cfg(windows)]
fn autostart_get() -> Result<bool, String> {
    use winreg::{enums::*, RegKey};
    let run = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(r"Software\Microsoft\Windows\CurrentVersion\Run", KEY_READ)
        .map_err(|_| "No se pudo leer el inicio automático de Windows.".to_string())?;
    let value: String = match run.get_value("Nova") {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err("No se pudo leer el inicio automático de Windows.".into()),
    };
    Ok(registry_value_matches(&value, &executable()?))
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
fn autostart_get() -> Result<bool, String> { Err("El inicio automático solo está disponible en Windows.".into()) }
#[cfg(not(windows))]
fn autostart_set(_: bool) -> Result<(), String> { Err("El inicio automático solo está disponible en Windows.".into()) }

pub fn get() -> Result<Value, String> {
    Ok(settings_json(super::WIDGET_ENABLED.load(std::sync::atomic::Ordering::SeqCst), autostart_get()?))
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
    fn settings_json_uses_public_boolean_fields() {
        assert_eq!(settings_json(true, false), serde_json::json!({"widget": true, "autostart": false}));
        assert_eq!(settings_json(false, true), serde_json::json!({"widget": false, "autostart": true}));
    }
}
