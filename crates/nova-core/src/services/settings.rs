//! Core-wide brain persona persistence.
use crate::brain::BrainEnv;
use serde::{Deserialize, Serialize};
use std::{fs, io::{self, Write}, path::Path, sync::atomic::{AtomicU64, Ordering}};

#[derive(Serialize, Deserialize)]
struct Settings {
    persona: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    brain_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    brain_thinking: Option<String>,
}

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

pub(crate) fn set_brain(state: &Path, model: &str, level: &str) -> io::Result<()> {
    let mut settings = read_existing(state)?.unwrap_or_else(|| Settings {
        persona: "gentleman".into(), brain_model: None, brain_thinking: None,
    });
    settings.brain_model = Some(model.into());
    settings.brain_thinking = Some(level.into());
    let mut data = serde_json::to_vec(&settings)?;
    data.push(b'\n');
    atomic_write(&state.join("settings.json"), &data)
}

pub(crate) fn clear_brain(state: &Path) -> io::Result<()> {
    let Some(mut settings) = read_existing(state)? else { return Ok(()); };
    settings.brain_model = None;
    settings.brain_thinking = None;
    let mut data = serde_json::to_vec(&settings)?;
    data.push(b'\n');
    atomic_write(&state.join("settings.json"), &data)
}

pub(crate) fn matches_files(state: &Path, env: &BrainEnv, persona: &str) -> bool {
    if !matches!(read_state(state), Ok(Some(current)) if current == persona) {
        return false;
    }
    let (global, project) = env.persona_paths();
    [global, project].iter().all(|path| {
        fs::read(path).ok()
            .and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).ok())
            .is_some_and(|value| value.get("mode").and_then(|mode| mode.as_str()) == Some(persona))
    })
}

pub(crate) fn set(state: &Path, env: &BrainEnv, persona: &str) -> io::Result<()> {
    if !valid(persona) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid persona"));
    }
    let (global, project) = env.persona_paths();
    let paths = [global, project];
    let mut previous = Vec::new();
    for path in &paths {
        match fs::read(path) {
            Ok(data) => previous.push(Some(data)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => previous.push(None),
            Err(error) => return Err(error),
        }
    }
    let data = format!("{{\"mode\":\"{persona}\"}}\n");
    // A persona set has historically repaired malformed settings. Preserve that
    // behavior while retaining brain fields when the existing file is valid.
    let existing = match read_existing(state) {
        Ok(existing) => existing,
        Err(error) if error.kind() == io::ErrorKind::InvalidData => None,
        Err(error) => return Err(error),
    };
    let mut settings = existing.unwrap_or_else(|| Settings {
        persona: "gentleman".into(), brain_model: None, brain_thinking: None,
    });
    settings.persona = persona.into();
    let mut settings = serde_json::to_vec(&settings)?;
    settings.push(b'\n');
    let mut written = 0;
    let result = (|| {
        for path in &paths {
            atomic_write(path, data.as_bytes())?;
            written += 1;
        }
        atomic_write(&state.join("settings.json"), &settings)
    })();
    if let Err(error) = result {
        for index in (0..written).rev() {
            let restored = match &previous[index] {
                Some(data) => atomic_write(&paths[index], data),
                None => fs::remove_file(&paths[index]),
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
        let (global, project) = env.persona_paths();
        atomic_write(&global, data.as_bytes())?;
        atomic_write(&project, data.as_bytes())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
