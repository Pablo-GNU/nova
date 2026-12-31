//! Core-wide brain persona persistence.
use crate::{brain::BrainEnv, brain_fs::BrainRoot};
use serde::{Deserialize, Serialize};
use std::{fs, io::{self, Write}, path::Path, sync::atomic::{AtomicU64, Ordering}};

#[derive(Serialize, Deserialize)]
struct Settings {
    persona: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    brain_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    brain_thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    time_zone: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    location_time_zone: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_time_zone: Option<serde_json::Value>,
}

static SETTINGS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn valid(persona: &str) -> bool {
    matches!(persona, "gentleman" | "neutral")
}

fn read_existing(state: &Path) -> io::Result<Option<Settings>> {
    let data = match fs::read(state.join("settings.json")) {
        Ok(data) => data,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let settings: Settings = serde_json::from_slice(&data).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if !valid(&settings.persona) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid persona"));
    }
    Ok(Some(settings))
}

pub(crate) fn read_state(state: &Path) -> io::Result<Option<String>> {
    read_existing(state).map(|settings| settings.map(|settings| settings.persona))
        .map_err(|error| io::Error::new(error.kind(), format!("cannot read persona settings: {error}")))
}

pub(crate) fn get(state: &Path) -> io::Result<String> {
    Ok(read_state(state)?.unwrap_or_else(|| "gentleman".into()))
}

pub(crate) fn get_brain(state: &Path) -> io::Result<Option<(String, String)>> {
    Ok(read_existing(state)?.and_then(|settings| settings.brain_model.zip(settings.brain_thinking)))
}

fn normalize_location(value: &str) -> io::Result<Option<String>> {
    if value.chars().any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid location"));
    }
    let value = value.trim();
    if value.chars().count() > 100 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid location"));
    }
    Ok((!value.is_empty()).then(|| value.to_owned()))
}

pub(crate) fn get_location(state: &Path) -> io::Result<Option<String>> {
    Ok(read_existing(state)?.and_then(|settings| settings.default_location)
        .and_then(|value| normalize_location(&value).ok().flatten()))
}

pub(crate) fn set_location(state: &Path, value: &str) -> io::Result<Option<String>> {
    let location = normalize_location(value)?;
    let _guard = SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut settings = read_existing(state)?.unwrap_or_else(default_settings);
    settings.default_location = location.clone();
    let mut data = serde_json::to_vec(&settings)?;
    data.push(b'\n');
    atomic_write(&state.join("settings.json"), &data)?;
    Ok(location)
}

fn default_settings() -> Settings {
    Settings { persona: "gentleman".into(), brain_model: None, brain_thinking: None, default_location: None, time_zone: None, location_time_zone: None, last_time_zone: None }
}

pub(crate) fn get_time_zone(state: &Path) -> io::Result<Option<chrono_tz::Tz>> {
    Ok(read_existing(state)?.and_then(|s| s.time_zone).and_then(|v| v.as_str().and_then(|s| super::time_zone::parse(s).ok())))
}

pub(crate) fn get_last_time_zone(state: &Path) -> io::Result<Option<chrono_tz::Tz>> {
    Ok(read_existing(state)?.and_then(|s| s.last_time_zone).and_then(|v| v.as_str().and_then(|s| super::time_zone::parse(s).ok())))
}

pub(crate) fn set_last_time_zone(state: &Path, zone: chrono_tz::Tz) -> io::Result<()> {
    let _guard = SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut settings = read_existing(state)?.unwrap_or_else(default_settings);
    if settings.last_time_zone.as_ref().and_then(|v| v.as_str()).and_then(|s| super::time_zone::parse(s).ok()) == Some(zone) { return Ok(()); }
    settings.last_time_zone = Some(serde_json::Value::String(zone.name().into()));
    let mut data = serde_json::to_vec(&settings)?; data.push(b'\n');
    atomic_write(&state.join("settings.json"), &data)
}

pub(crate) fn set_time_zone(state: &Path, zone: Option<&str>) -> io::Result<()> {
    let zone = zone.map(|s| super::time_zone::parse(s).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))).transpose()?;
    let _guard = SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut settings = read_existing(state)?.unwrap_or_else(default_settings);
    settings.time_zone = zone.map(|z| serde_json::Value::String(z.name().into()));
    let mut data = serde_json::to_vec(&settings)?; data.push(b'\n');
    atomic_write(&state.join("settings.json"), &data)
}

pub(crate) fn location_zone_cache(state: &Path) -> Option<(String, Option<chrono_tz::Tz>)> {
    let settings = read_existing(state).ok()??;
    let cache = settings.location_time_zone?;
    let location = normalize_location(cache.get("location")?.as_str()?).ok()??;
    let value = cache.get("zone")?;
    let zone = if value.is_null() { None } else { Some(super::time_zone::parse(value.as_str()?).ok()?) };
    Some((location, zone))
}

pub(crate) fn cached_location_answer(state: &Path) -> Option<Option<chrono_tz::Tz>> {
    let location = get_location(state).ok()??;
    let (cached, zone) = location_zone_cache(state)?;
    (location == cached).then_some(zone)
}

pub(crate) fn cached_location_zone(state: &Path) -> Option<chrono_tz::Tz> {
    cached_location_answer(state).flatten()
}

pub(crate) fn set_location_zone(state: &Path, location: &str, zone: impl Into<Option<chrono_tz::Tz>>) -> io::Result<()> {
    let zone = zone.into();
    let Some(location) = normalize_location(location)? else { return Ok(()); };
    let _guard = SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut settings) = read_existing(state)? else { return Ok(()); };
    if settings.default_location.as_deref().and_then(|s| normalize_location(s).ok().flatten()).as_deref() != Some(&location) { return Ok(()); }
    settings.location_time_zone = Some(serde_json::json!({"location": location, "zone": zone.map(|z| z.name())}));
    let mut data = serde_json::to_vec(&settings)?; data.push(b'\n');
    atomic_write(&state.join("settings.json"), &data)
}

pub(crate) fn set_brain(state: &Path, model: &str, level: &str) -> io::Result<()> {
    let _guard = SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut settings = read_existing(state)?.unwrap_or_else(default_settings);
    settings.brain_model = Some(model.into());
    settings.brain_thinking = Some(level.into());
    let mut data = serde_json::to_vec(&settings)?;
    data.push(b'\n');
    atomic_write(&state.join("settings.json"), &data)
}

pub(crate) fn clear_brain(state: &Path) -> io::Result<()> {
    let _guard = SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut settings) = read_existing(state)? else { return Ok(()); };
    settings.brain_model = None;
    settings.brain_thinking = None;
    let mut data = serde_json::to_vec(&settings)?;
    data.push(b'\n');
    atomic_write(&state.join("settings.json"), &data)
}

const PERSONA_MAX: u64 = 64 * 1024;

fn open_root(env: &BrainEnv) -> io::Result<BrainRoot> {
    fs::create_dir_all(&env.root)?;
    BrainRoot::open(&env.root)
}

fn unsafe_or_missing(error: &io::Error) -> bool {
    if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidData) { return true; }
    #[cfg(unix)]
    if matches!(error.raw_os_error(), Some(code) if code == rustix::io::Errno::LOOP.raw_os_error() || code == rustix::io::Errno::NOTDIR.raw_os_error()) { return true; }
    false
}

pub(crate) fn matches_files(state: &Path, env: &BrainEnv, persona: &str) -> bool {
    if !matches!(read_state(state), Ok(Some(current)) if current == persona) {
        return false;
    }
    let Ok(root) = BrainRoot::open(&env.root) else { return false; };
    BrainEnv::persona_relative_paths().iter().all(|path| {
        root.read(path, PERSONA_MAX).ok()
            .and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).ok())
            .is_some_and(|value| value.get("mode").and_then(|mode| mode.as_str()) == Some(persona))
    })
}

pub(crate) fn set(state: &Path, env: &BrainEnv, persona: &str) -> io::Result<()> {
    if !valid(persona) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid persona"));
    }
    let root = open_root(env)?;
    let paths = BrainEnv::persona_relative_paths();
    let mut previous = Vec::new();
    for path in &paths {
        match root.read(path, PERSONA_MAX) {
            Ok(data) => previous.push(Some(data)),
            Err(error) if unsafe_or_missing(&error) => previous.push(None),
            Err(error) => return Err(error),
        }
    }
    let data = format!("{{\"mode\":\"{persona}\"}}\n");
    // A persona set has historically repaired malformed settings. Preserve that
    // behavior while retaining brain fields when the existing file is valid.
    let _guard = SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let existing = match read_existing(state) {
        Ok(existing) => existing,
        Err(error) if error.kind() == io::ErrorKind::InvalidData => None,
        Err(error) => return Err(error),
    };
    let mut settings = existing.unwrap_or_else(default_settings);
    settings.persona = persona.into();
    let mut settings = serde_json::to_vec(&settings)?;
    settings.push(b'\n');
    let mut written = 0;
    let result = (|| {
        for path in &paths {
            root.write_atomic(path, data.as_bytes(), 0o600)?;
            written += 1;
        }
        atomic_write(&state.join("settings.json"), &settings)
    })();
    if let Err(error) = result {
        for index in (0..written).rev() {
            let restored = match &previous[index] {
                Some(data) => root.write_atomic(paths[index], data, 0o600),
                None => root.remove_file(paths[index]),
            };
            if let Err(restore_error) = restored {
                eprintln!("failed to restore persona file {}: {restore_error}", paths[index].display());
            }
        }
        return Err(error);
    }
    Ok(())
}

pub(crate) fn reconcile(state: &Path, env: &BrainEnv) -> io::Result<()> {
    if let Some(settings) = read_existing(state)? {
        let data = format!("{{\"mode\":\"{}\"}}\n", settings.persona);
        let root = open_root(env)?;
        for path in BrainEnv::persona_relative_paths() {
            root.write_atomic(path, data.as_bytes(), 0o600)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn persona_symlinked_directory_is_rejected() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(tmp.path());
        let outside = tmp.path().join("outside"); fs::create_dir(&outside).unwrap();
        let persona = env.persona_paths().0;
        fs::create_dir_all(persona.parent().unwrap().parent().unwrap()).unwrap();
        symlink(&outside, persona.parent().unwrap()).unwrap();
        assert!(set(tmp.path(), &env, "neutral").is_err());
        assert!(!outside.join("persona.json").exists());
        assert!(!tmp.path().join("settings.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn persona_final_symlink_is_repaired_without_touching_target() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(tmp.path());
        let outside = tmp.path().join("outside"); fs::write(&outside, b"outside").unwrap();
        let path = env.persona_paths().0;
        fs::create_dir_all(path.parent().unwrap()).unwrap(); symlink(&outside, &path).unwrap();
        set(tmp.path(), &env, "neutral").unwrap();
        assert_eq!(fs::read(&outside).unwrap(), b"outside");
        assert!(!fs::symlink_metadata(&path).unwrap().file_type().is_symlink());
        assert!(matches_files(tmp.path(), &env, "neutral"));
        reconcile(tmp.path(), &env).unwrap();
        assert!(matches_files(tmp.path(), &env, "neutral"));
    }

    #[test]
    fn brain_settings_preserve_persona_and_legacy_files() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path();
        let env = BrainEnv::new(state);
        fs::write(state.join("settings.json"), "{\"persona\":\"neutral\"}\n").unwrap();
        assert_eq!(get_brain(state).unwrap(), None);
        set_brain(state, "provider/model", "high").unwrap();
        assert_eq!(get(state).unwrap(), "neutral");
        assert_eq!(get_brain(state).unwrap(), Some(("provider/model".into(), "high".into())));
        set(state, &env, "gentleman").unwrap();
        assert_eq!(get_brain(state).unwrap(), Some(("provider/model".into(), "high".into())));
    }

    #[test]
    fn explicit_persona_repairs_invalid_settings_even_when_files_match() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path();
        let env = BrainEnv::new(state);
        for persona in ["gentleman", "neutral"] {
            for invalid in ["{not json", "{\"persona\":\"bogus\"}"] {
                for path in [env.persona_paths().0, env.persona_paths().1] {
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(path, format!("{{\"mode\":\"{persona}\"}}")).unwrap();
                }
                fs::write(state.join("settings.json"), invalid).unwrap();
                assert!(!matches_files(state, &env, persona));
                set(state, &env, persona).unwrap();
                assert_eq!(get(state).unwrap(), persona);
                assert_eq!(fs::read_to_string(state.join("settings.json")).unwrap(), format!("{{\"persona\":\"{persona}\"}}\n"));
            }
        }
    }

    #[test]
    fn location_round_trip_validation_and_preservation() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path();
        let env = BrainEnv::new(state);
        fs::write(state.join("settings.json"), "{\"persona\":\"neutral\"}\n").unwrap();
        assert_eq!(get_location(state).unwrap(), None);
        set_brain(state, "provider/model", "high").unwrap();
        assert_eq!(set_location(state, "  Villa Ejemplo  ").unwrap().as_deref(), Some("Villa Ejemplo"));
        assert_eq!(get_location(state).unwrap().as_deref(), Some("Villa Ejemplo"));
        assert_eq!(get(state).unwrap(), "neutral");
        assert_eq!(get_brain(state).unwrap(), Some(("provider/model".into(), "high".into())));
        set(state, &env, "gentleman").unwrap();
        set_brain(state, "provider/other", "low").unwrap();
        assert_eq!(get_location(state).unwrap().as_deref(), Some("Villa Ejemplo"));
        clear_brain(state).unwrap();
        assert_eq!(get_location(state).unwrap().as_deref(), Some("Villa Ejemplo"));
        let hundred = "é".repeat(100);
        assert_eq!(set_location(state, &hundred).unwrap(), Some(hundred.clone()));
        for invalid in ["x".repeat(101), "Villa\nEjemplo".into(), "\n".into(), "Villa\u{7f}Ejemplo".into(), "Villa\u{2028}Ejemplo".into(), "Villa\u{2029}Ejemplo".into()] {
            let before = fs::read(state.join("settings.json")).unwrap();
            assert_eq!(set_location(state, &invalid).unwrap_err().kind(), io::ErrorKind::InvalidInput);
            assert_eq!(fs::read(state.join("settings.json")).unwrap(), before);
        }
        assert_eq!(set_location(state, "   ").unwrap(), None);
        assert_eq!(get_location(state).unwrap(), None);
        assert_eq!(set_location(state, "Villa Ejemplo").unwrap().as_deref(), Some("Villa Ejemplo"));
        assert_eq!(set_location(state, "").unwrap(), None);
        for invalid in ["x".repeat(101), "Villa\nEjemplo".into(), "   ".into(), "Villa\u{2028}Ejemplo".into(), "Villa\u{2029}Ejemplo".into()] {
            fs::write(state.join("settings.json"), serde_json::json!({"persona":"neutral", "default_location":invalid}).to_string()).unwrap();
            assert_eq!(get_location(state).unwrap(), None);
        }
    }

    #[test]
    fn time_zone_settings_cache_and_invalid_values() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path();
        set_location(state, "  Villa Ejemplo ").unwrap();
        set_location_zone(state, "Villa Ejemplo", chrono_tz::Europe::Madrid).unwrap();
        assert_eq!(cached_location_zone(state), Some(chrono_tz::Europe::Madrid));
        set_time_zone(state, Some("America/Mexico_City")).unwrap();
        assert_eq!(get_time_zone(state).unwrap(), Some(chrono_tz::America::Mexico_City));
        let before = fs::read(state.join("settings.json")).unwrap();
        assert!(set_time_zone(state, Some("bad")).is_err());
        assert_eq!(fs::read(state.join("settings.json")).unwrap(), before);
        set_location(state, "Otro Ejemplo").unwrap();
        set_location_zone(state, "Villa Ejemplo", chrono_tz::UTC).unwrap();
        assert_eq!(cached_location_zone(state), None);
        set_time_zone(state, None).unwrap();
        assert_eq!(get_time_zone(state).unwrap(), None);
        fs::write(state.join("settings.json"), r#"{"persona":"neutral","time_zone":42,"location_time_zone":{"zone":false}}"#).unwrap();
        assert_eq!(get_time_zone(state).unwrap(), None);
        assert_eq!(cached_location_zone(state), None);
        assert_eq!(get(state).unwrap(), "neutral");
    }

    #[test]
    fn last_time_zone_round_trip_and_damaged() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path();
        assert_eq!(get_last_time_zone(state).unwrap(), None);
        set_last_time_zone(state, chrono_tz::UTC).unwrap();
        assert_eq!(fs::read_to_string(state.join("settings.json")).unwrap(), "{\"persona\":\"gentleman\",\"last_time_zone\":\"UTC\"}\n");
        let before = fs::metadata(state.join("settings.json")).unwrap().modified().unwrap();
        set_last_time_zone(state, chrono_tz::UTC).unwrap();
        assert_eq!(fs::metadata(state.join("settings.json")).unwrap().modified().unwrap(), before);
        for value in [serde_json::json!(42), serde_json::json!("bad"), serde_json::json!({})] {
            fs::write(state.join("settings.json"), serde_json::json!({"persona":"neutral", "last_time_zone":value}).to_string()).unwrap();
            assert_eq!(get_last_time_zone(state).unwrap(), None);
            set_last_time_zone(state, chrono_tz::America::Mexico_City).unwrap();
            assert_eq!(get(state).unwrap(), "neutral");
            assert_eq!(get_last_time_zone(state).unwrap(), Some(chrono_tz::America::Mexico_City));
        }
    }

    #[test]
    fn settings_concurrent_brain_and_time_zone_updates() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path();
        for _ in 0..100 {
            clear_brain(state).unwrap();
            set_time_zone(state, None).unwrap();
            std::thread::scope(|scope| {
                let a = scope.spawn(|| set_brain(state, "provider/model", "high").unwrap());
                let b = scope.spawn(|| set_time_zone(state, Some("America/Mexico_City")).unwrap());
                a.join().unwrap();
                b.join().unwrap();
            });
            assert_eq!(get_brain(state).unwrap(), Some(("provider/model".into(), "high".into())));
            assert_eq!(get_time_zone(state).unwrap(), Some(chrono_tz::America::Mexico_City));
        }
    }

    #[test]
    fn settings_round_trip_and_reject_invalid() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path();
        let env = BrainEnv::new(state);
        assert_eq!(get(state).unwrap(), "gentleman");
        set(state, &env, "neutral").unwrap();
        assert_eq!(get(state).unwrap(), "neutral");
        assert_eq!(fs::read_to_string(state.join("settings.json")).unwrap(), "{\"persona\":\"neutral\"}\n");
        for path in [env.persona_paths().0, env.persona_paths().1] {
            assert_eq!(fs::read_to_string(path).unwrap(), "{\"mode\":\"neutral\"}\n");
        }
        assert!(set(state, &env, "gentle").is_err());
        assert_eq!(get(state).unwrap(), "neutral");
    }
}

fn atomic_write(path: &Path, data: &[u8]) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().ok_or_else(|| io::Error::other("persona path has no parent"))?;
    fs::create_dir_all(dir)?;
    let temp = dir.join(format!(".persona-{}-{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp)?;
    let result = (|| {
        file.write_all(data)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() { let _ = fs::remove_file(&temp); }
    result
}
