//! Core-wide brain persona persistence.
use crate::brain::BrainEnv;
use serde::{Deserialize, Serialize};
use std::{fs, io::{self, Write}, path::Path, sync::atomic::{AtomicU64, Ordering}};

#[derive(Serialize, Deserialize)]
struct Settings {
    persona: String,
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

pub(crate) fn get(state: &Path) -> io::Result<String> {
    match read_existing(state) {
        Ok(settings) => Ok(settings.map_or_else(|| "gentleman".into(), |settings| settings.persona)),
        Err(error) => {
            eprintln!("cannot read persona settings, using gentleman: {error}");
            Ok("gentleman".into())
        }
    }
}

pub(crate) fn set(state: &Path, env: &BrainEnv, persona: &str) -> io::Result<()> {
    if !valid(persona) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid persona"));
    }
    let data = format!("{{\"persona\":\"{persona}\"}}\n");
    atomic_write(&state.join("settings.json"), data.as_bytes())?;
    reconcile(state, env).inspect_err(|error| {
        eprintln!("settings persona reconciliation failed after persisting settings.json: {error}");
    })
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
