use serde_json::{json, Value};

pub fn settings_json(widget: bool, voice: bool, autostart: Result<&str, String>) -> Value {
    let autostart = match autostart {
        Ok(state) => json!({"state": state}),
        Err(error) => json!({"error": error}),
    };
    json!({"widget": widget, "voice": voice, "autostart": autostart})
}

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
fn save_voice_settings_in(dir: &std::path::Path, settings: &VoiceSettings) -> std::io::Result<()> {
    nova_control_core::save_json_in(dir, "voice.json", &json!({"speak": settings.speak, "input_device": settings.input_device, "output_device": settings.output_device}).to_string())
}
fn save_voice_in(dir: &std::path::Path, enabled: bool) -> std::io::Result<()> {
    let mut settings = load_voice_settings_in(dir);
    settings.speak = enabled;
    save_voice_settings_in(dir, &settings)
}
static VOICE_SETTINGS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub fn voice_settings(dir: &std::path::Path) -> Result<VoiceSettings, String> {
    let _guard = VOICE_SETTINGS_LOCK.lock().unwrap();
    Ok(load_voice_settings_in(dir))
}
pub fn voice(dir: &std::path::Path) -> Result<bool, String> { Ok(voice_settings(dir)?.speak) }
pub fn set_voice(dir: &std::path::Path, enabled: bool) -> Result<(), String> {
    let _guard = VOICE_SETTINGS_LOCK.lock().unwrap();
    save_voice_in(dir, enabled).map_err(|e| e.to_string())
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
pub fn set_voice_device(dir: &std::path::Path, kind: DeviceKind, name: Option<String>) -> Result<(), String> {
    let _guard = VOICE_SETTINGS_LOCK.lock().unwrap();
    set_voice_device_in(dir, kind, name).map_err(|e| e.to_string())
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
pub fn get(
    dir: Result<&std::path::Path, String>, widget: bool, autostart: Result<&str, String>,
    mobile: bool,
) -> Value {
    settings_for_platform(widget, dir.and_then(voice), autostart, mobile)
}

static CORE_ALTERNATIVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub fn core_alternative(dir: &std::path::Path) -> Result<Option<String>, String> {
    let _guard = CORE_ALTERNATIVE_LOCK.lock().map_err(|e| e.to_string())?;
    nova_control_core::load_core_alternative(dir)
}
pub fn set_core_alternative(dir: &std::path::Path, address: String) -> Result<(), String> {
    let _guard = CORE_ALTERNATIVE_LOCK.lock().map_err(|e| e.to_string())?;
    nova_control_core::save_core_alternative(dir, &address)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_persistence_defaults_off_and_round_trips() {
        let dir = std::env::temp_dir().join(format!("nova-voice-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!load_voice_settings_in(&dir).speak);
        std::fs::write(dir.join("voice.json"), "not json").unwrap();
        assert!(!load_voice_settings_in(&dir).speak);
        std::fs::write(dir.join("voice.json"), r#"{"speak":"true"}"#).unwrap();
        assert!(!load_voice_settings_in(&dir).speak);
        save_voice_in(&dir, true).unwrap();
        assert!(load_voice_settings_in(&dir).speak);
        save_voice_in(&dir, false).unwrap();
        assert!(!load_voice_settings_in(&dir).speak);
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
        assert!(load_voice_settings_in(&dir).speak);
        save_voice_in(&dir, false).unwrap();
        assert!(!load_voice_settings_in(&dir).speak);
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
        assert!(!load_voice_settings_in(&dir).speak);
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
        assert!(load_voice_settings_in(&dir).speak);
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

#[cfg(test)]
mod compatibility_tests {
    use super::*;
    use std::{fs, path::PathBuf};

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "nova-settings-compat-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    .unwrap().as_nanos()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) { fs::remove_dir_all(&self.0).unwrap(); }
    }

    #[test]
    fn files_and_get_are_compatible_with_the_existing_app() {
        let dir = Scratch::new();
        fs::write(dir.0.join("voice.json"),
            r#"{"speak":true,"input_device":"mic","output_device":"speaker"}"#).unwrap();
        fs::write(dir.0.join("core-alternative.json"), r#""host.example:443""#).unwrap();
        assert_eq!(voice_settings(&dir.0).unwrap(), VoiceSettings {
            speak: true, input_device: Some("mic".into()), output_device: Some("speaker".into()),
        });
        assert_eq!(core_alternative(&dir.0).unwrap().as_deref(), Some("host.example:443"));
        assert_eq!(get(Ok(&dir.0), true, Ok("enabled"), false),
            json!({"widget": true, "voice": true, "autostart": {"state": "enabled"}}));
        assert_eq!(get(Ok(&dir.0), true, Ok("enabled"), true),
            json!({"widget": false, "voice": true, "autostart": {"state": "enabled"},
                "platform": "mobile"}));
        set_voice(&dir.0, false).unwrap();
        assert_eq!(fs::read_to_string(dir.0.join("voice.json")).unwrap(),
            r#"{"input_device":"mic","output_device":"speaker","speak":false}"#);
        set_core_alternative(&dir.0, "other.example:444".into()).unwrap();
        assert_eq!(fs::read_to_string(dir.0.join("core-alternative.json")).unwrap(),
            r#""other.example:444""#);
        assert_eq!(get(Err("missing state dir".into()), true, Err("error".into()), false),
            json!({"widget": true, "voice": false, "autostart": {"error": "error"}}));
    }
}
