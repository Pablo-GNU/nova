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

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VoiceSettings {
    pub speak: bool,
    pub input_device: Option<String>,
    pub output_device: Option<String>,
}

fn parse_voice(json: &str) -> VoiceSettings {
    let value = serde_json::from_str::<Value>(json).unwrap_or(Value::Null);
    VoiceSettings {
        speak: value.get("speak").and_then(Value::as_bool).unwrap_or(false),
        input_device: value.get("input_device").and_then(Value::as_str).map(str::to_owned),
        output_device: value.get("output_device").and_then(Value::as_str).map(str::to_owned),
    }
}
fn load_voice_settings_in(dir: &std::path::Path) -> VoiceSettings {
    std::fs::read_to_string(dir.join("voice.json")).map(|s| parse_voice(&s)).unwrap_or_default()
}
fn load_voice_in(dir: &std::path::Path) -> bool { load_voice_settings_in(dir).speak }
fn save_voice_settings_in(dir: &std::path::Path, settings: &VoiceSettings) -> std::io::Result<()> {
    super::save_json_in(dir, "voice.json", &json!({"speak": settings.speak, "input_device": settings.input_device, "output_device": settings.output_device}).to_string())
}
fn save_voice_in(dir: &std::path::Path, enabled: bool) -> std::io::Result<()> {
    let mut settings = load_voice_settings_in(dir);
    settings.speak = enabled;
    save_voice_settings_in(dir, &settings)
}
static VOICE_SETTINGS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub fn voice_settings() -> Result<VoiceSettings, String> {
    let _guard = VOICE_SETTINGS_LOCK.lock().unwrap();
    Ok(load_voice_settings_in(&super::bridge::state_dir()?))
}
pub fn voice() -> Result<bool, String> { Ok(voice_settings()?.speak) }
pub fn set_voice(enabled: bool) -> Result<(), String> {
    let _guard = VOICE_SETTINGS_LOCK.lock().unwrap();
    save_voice_in(&super::bridge::state_dir()?, enabled).map_err(|e| e.to_string())
}

pub const DEFAULT_DEVICE: &str = "default";
#[derive(Clone, Copy)]
pub enum DeviceKind { Input, Output }
fn set_voice_device_in(dir: &std::path::Path, kind: DeviceKind, name: Option<String>) -> std::io::Result<()> {
    let mut settings = load_voice_settings_in(dir);
    let name = name.filter(|name| name != DEFAULT_DEVICE);
    match kind { DeviceKind::Input => settings.input_device = name, DeviceKind::Output => settings.output_device = name }
    save_voice_settings_in(dir, &settings)
}
pub fn set_voice_device(kind: DeviceKind, name: Option<String>) -> Result<(), String> {
    let _guard = VOICE_SETTINGS_LOCK.lock().unwrap();
    set_voice_device_in(&super::bridge::state_dir()?, kind, name).map_err(|e| e.to_string())
}

// Returns the matching index, or None for the system default, and whether it is missing.
pub fn pick_device(names: &[String], saved: Option<&str>) -> (Option<usize>, bool) {
    match saved {
        None | Some(DEFAULT_DEVICE) => (None, false),
        Some(name) => match names.iter().position(|candidate| candidate == name) {
            Some(index) => (Some(index), false),
            None => (None, true),
        },
    }
}
fn settings_with_voice(widget: bool, voice: Result<bool, String>, autostart: Result<&str, String>) -> Value {
    let voice = voice.unwrap_or_else(|error| { eprintln!("No se pudo leer el ajuste de voz: {error}"); false });
    settings_json(widget, voice, autostart)
}
pub fn sync_result<E: std::fmt::Display>(result: Result<(), E>) -> Result<(), String> {
    result.map_err(|error| {
        eprintln!("No se pudo sincronizar la voz: {error}");
        "No se pudo aplicar ahora; se aplicará al reconectar.".to_string()
    })
}
pub fn rejection_notice(save: impl FnOnce() -> Result<(), String>) -> String {
    match save() {
        Ok(()) => "Tu Nova no puede hablar en este equipo.".to_string(),
        Err(error) => format!("Tu Nova no puede hablar en este equipo. No se pudo guardar el ajuste: {error}"),
    }
}
fn settings_for_platform(widget: bool, voice: Result<bool, String>, autostart: Result<&str, String>, mobile: bool) -> Value {
    let mut value = settings_with_voice(widget && !mobile, voice, autostart);
    if mobile { value["platform"] = json!("mobile"); }
    value
}
pub fn get() -> Result<Value, String> {
    Ok(settings_for_platform(super::WIDGET_ENABLED.load(std::sync::atomic::Ordering::SeqCst), voice(), autostart_get(), cfg!(mobile)))
}
pub fn set_autostart(enabled: bool) -> Result<(), String> { autostart_set(enabled) }

static CORE_ALTERNATIVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub fn core_alternative() -> Result<Option<String>, String> {
    let _guard = CORE_ALTERNATIVE_LOCK.lock().map_err(|e| e.to_string())?;
    let path = super::bridge::state_dir()?.join("core-alternative.json");
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let value: Option<String> = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    nova_control_core::ordered_core_addresses(&[], value.as_deref()).map_err(|e| e.to_string())?;
    Ok(value.filter(|v| !v.is_empty()))
}
pub fn set_core_alternative(address: String) -> Result<(), String> {
    let address = address.trim();
    nova_control_core::ordered_core_addresses(&[], Some(address))
        .map_err(|_| "Dirección inválida. Usa host:puerto.".to_string())?;
    let _guard = CORE_ALTERNATIVE_LOCK.lock().map_err(|e| e.to_string())?;
    let value = if address.is_empty() { None } else { Some(address) };
    super::save_json_in(&super::bridge::state_dir()?, "core-alternative.json", &json!(value).to_string())
        .map_err(|e| e.to_string())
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
    fn changing_speak_preserves_saved_devices_and_migrates_legacy_json() {
        let dir = std::env::temp_dir().join(format!("nova-voice-devices-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("voice.json"), r#"{"speak":true,"input_device":"mic","output_device":"speaker"}"#).unwrap();
        save_voice_in(&dir, false).unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("voice.json")).unwrap()).unwrap();
        assert_eq!(saved["speak"], false);
        assert_eq!(saved["input_device"], "mic");
        assert_eq!(saved["output_device"], "speaker");
        std::fs::write(dir.join("voice.json"), r#"{"speak":true}"#).unwrap();
        assert!(load_voice_in(&dir));
        save_voice_in(&dir, false).unwrap();
        assert!(!load_voice_in(&dir));
        std::fs::remove_file(dir.join("voice.json")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn device_setters_preserve_other_settings_and_accept_default() {
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }
        let dir = Scratch(std::env::temp_dir().join(format!("nova-voice-device-setters-{}", std::process::id())));
        std::fs::create_dir(&dir.0).unwrap();
        save_voice_in(&dir.0, true).unwrap();
        set_voice_device_in(&dir.0, DeviceKind::Input, Some("mic".into())).unwrap();
        set_voice_device_in(&dir.0, DeviceKind::Output, Some("speaker".into())).unwrap();
        assert_eq!(load_voice_settings_in(&dir.0), VoiceSettings { speak: true, input_device: Some("mic".into()), output_device: Some("speaker".into()) });
        set_voice_device_in(&dir.0, DeviceKind::Input, None).unwrap();
        set_voice_device_in(&dir.0, DeviceKind::Output, Some(DEFAULT_DEVICE.into())).unwrap();
        assert_eq!(load_voice_settings_in(&dir.0), VoiceSettings { speak: true, ..Default::default() });
    }

    #[test]
    fn device_selection_falls_back_only_for_missing_saved_names() {
        let names = vec!["mic".to_string(), "speaker".to_string()];
        assert_eq!(pick_device(&names, None), (None, false));
        assert_eq!(pick_device(&names, Some("default")), (None, false));
        assert_eq!(pick_device(&names, Some("speaker")), (Some(1), false));
        assert_eq!(pick_device(&names, Some("missing")), (None, true));
    }

    #[test]
    fn legacy_and_extended_voice_json_are_loaded() {
        assert_eq!(parse_voice(r#"{"speak":true}"#), VoiceSettings { speak: true, ..Default::default() });
        assert_eq!(parse_voice(r#"{"speak":false,"input_device":"mic","output_device":"speaker"}"#), VoiceSettings { speak: false, input_device: Some("mic".into()), output_device: Some("speaker".into()) });
        assert_eq!(parse_voice("not json"), VoiceSettings::default());
    }

    #[test]
    fn missing_state_dir_does_not_hide_other_settings() {
        assert_eq!(settings_with_voice(true, Err("missing state dir".into()), Ok("enabled")), json!({"widget":true,"voice":false,"autostart":{"state":"enabled"}}));
    }

    #[test]
    fn rejection_persists_off_and_reports_failures() {
        let dir = std::env::temp_dir().join(format!("nova-voice-rejection-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        save_voice_in(&dir, true).unwrap();
        assert_eq!(rejection_notice(|| save_voice_in(&dir, false).map_err(|e| e.to_string())), "Tu Nova no puede hablar en este equipo.");
        assert!(!load_voice_in(&dir));
        assert_eq!(rejection_notice(|| Err("fallo".into())), "Tu Nova no puede hablar en este equipo. No se pudo guardar el ajuste: fallo");
        std::fs::remove_file(dir.join("voice.json")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn sync_failure_reports_notice_without_changing_persisted_value() {
        let dir = std::env::temp_dir().join(format!("nova-voice-sync-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        save_voice_in(&dir, true).unwrap();
        assert_eq!(sync_result(Err("local failure")), Err("No se pudo aplicar ahora; se aplicará al reconectar.".into()));
        assert!(load_voice_in(&dir));
        assert_eq!(sync_result::<&str>(Ok(())), Ok(()));
        std::fs::remove_file(dir.join("voice.json")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn platform_settings_hides_widget_only_on_mobile() {
        let desktop = settings_for_platform(true, Ok(true), Ok("enabled"), false);
        assert_eq!(desktop, json!({"widget": true, "voice": true, "autostart": {"state": "enabled"}}));
        let mobile = settings_for_platform(true, Ok(true), Ok("enabled"), true);
        assert_eq!(mobile, json!({"widget": false, "voice": true, "autostart": {"state": "enabled"}, "platform": "mobile"}));
    }

    #[test]
    fn settings_json_uses_public_boolean_fields() {
        assert_eq!(settings_json(true, true, Ok("disabled")), serde_json::json!({"widget": true, "voice": true, "autostart": {"state": "disabled"}}));
        assert_eq!(settings_json(false, false, Ok("enabled")), serde_json::json!({"widget": false, "voice": false, "autostart": {"state": "enabled"}}));
    }
}
