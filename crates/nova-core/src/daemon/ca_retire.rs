//! Crash-safe promotion of a successor certificate authority.
use std::{
    fs, io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt}, path::Path,
};

use nova_pki::{Ca, PkiKey};
use serde::{Deserialize, Serialize};

use super::init::Error;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    NothingToDo,
    Retired { fingerprint: String },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker { old: String, new: String }

fn invalid(message: &str) -> Error {
    nova_pki::Error::InvalidMaterial(message.into()).into()
}

fn exists(path: &Path, directory: bool) -> Result<bool, Error> {
    match fs::symlink_metadata(path) {
        Ok(m) if if directory { m.file_type().is_dir() } else { m.file_type().is_file() } => {
            Ok(true)
        }
        Ok(_) => Err(invalid("CA retirement path has invalid type")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn sync(dir: &Path) -> Result<(), Error> {
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

fn read(path: &Path) -> Result<Vec<u8>, Error> {
    if !exists(path, false)? { return Err(invalid("missing retirement file")); }
    let mut file = fs::OpenOptions::new().read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32).open(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn pair(dir: &Path) -> Result<Ca, Error> {
    if !exists(dir, true)? || !exists(&dir.join("ca.crt"), false)?
        || !exists(&dir.join("ca.key"), false)?
    {
        return Err(invalid("incomplete CA pair"));
    }
    Ca::load(dir).map_err(Into::into)
}

fn fingerprint(ca: &Ca) -> String { nova_pki::sha384_hex(ca.cert_der()) }

fn cert_fingerprint(path: &Path) -> Result<String, Error> {
    let cert = pem::parse(read(path)?).map_err(|_| invalid("invalid CA certificate"))?;
    Ok(nova_pki::sha384_hex(cert.contents()))
}

fn marker(dir: &Path) -> Result<Option<Marker>, Error> {
    let path = dir.join("retire.json");
    if !exists(&path, false)? { return Ok(None); }
    let marker: Marker = serde_json::from_slice(&read(&path)?)
        .map_err(|_| invalid("invalid retirement marker"))?;
    let valid = |s: &str| s.len() == 96 && s.bytes().all(|b| b.is_ascii_hexdigit()
        && !b.is_ascii_uppercase());
    if !valid(&marker.old) || !valid(&marker.new) || marker.old == marker.new {
        return Err(invalid("invalid retirement fingerprints"));
    }
    Ok(Some(marker))
}

#[cfg(test)]
thread_local! { static STOP: std::cell::Cell<u8> = const { std::cell::Cell::new(0) }; }
fn stop(_step: u8) -> Result<(), Error> {
    #[cfg(test)]
    if STOP.with(|s| s.get() == _step) {
        return Err(std::io::Error::other("injected stop").into());
    }
    Ok(())
}

pub(crate) fn retire(dir: &Path) -> Result<Outcome, Error> {
    if !exists(dir, true)? { return Err(invalid("missing CA directory")); }
    if marker(dir)?.is_some() { return recover(dir); }
    let next_dir = dir.join("next");
    if !exists(&next_dir, true)? { return Ok(Outcome::NothingToDo); }
    let current = pair(dir)?;
    let next = pair(&next_dir)?;
    let old = fingerprint(&current);
    let new = fingerprint(&next);
    if old == new { return Err(invalid("identical CA pairs")); }
    stop(1)?;
    let retired = dir.join("retired");
    if !exists(&retired, true)? {
        fs::DirBuilder::new().mode(0o700).create(&retired)?;
        sync(dir)?;
    }
    stop(2)?;
    let data = serde_json::to_vec(&Marker { old, new }).map_err(|_| invalid("marker encoding"))?;
    let tmp = dir.join("retire.json.tmp");
    if exists(&tmp, false)? { return Err(invalid("retirement marker temporary file exists")); }
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32).open(&tmp)?;
    file.write_all(&data)?;
    file.sync_all()?;
    fs::rename(&tmp, dir.join("retire.json"))?;
    sync(dir)?;
    stop(3)?;
    recover(dir)
}

fn overwrite(path: &Path) -> Result<(), Error> {
    let mut file = fs::OpenOptions::new().write(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32).open(path)?;
    let mut left = file.metadata()?.len();
    file.seek(SeekFrom::Start(0))?;
    let zeros = [0u8; 4096];
    while left > 0 {
        let count = left.min(zeros.len() as u64) as usize;
        file.write_all(&zeros[..count])?;
        left -= count as u64;
    }
    file.sync_all()?;
    Ok(())
}

pub(crate) fn recover(dir: &Path) -> Result<Outcome, Error> {
    if !exists(dir, true)? { return Err(invalid("missing CA directory")); }
    let Some(m) = marker(dir)? else { return Ok(Outcome::NothingToDo) };
    let retired = dir.join("retired");
    if !exists(&retired, true)? { return Err(invalid("missing retired directory")); }
    let key = dir.join("ca.key");
    let cert = dir.join("ca.crt");
    let dying = retired.join(format!("{}.key.dying", m.old));
    let archive = retired.join(format!("{}.crt", m.old));
    let next_dir = dir.join("next");
    for path in [&key, &cert, &dying, &archive] { exists(path, false)?; }
    let current = pair(dir).ok();
    let already_new = current.as_ref().is_some_and(|ca| fingerprint(ca) == m.new);
    let next = if already_new { None } else {
        let next = pair(&next_dir)?;
        if fingerprint(&next) != m.new { return Err(invalid("foreign retirement marker")); }
        Some(next)
    };
    if exists(&archive, false)? && cert_fingerprint(&archive)? != m.old {
        return Err(invalid("foreign archived certificate"));
    }
    if exists(&cert, false)? {
        let id = cert_fingerprint(&cert)?;
        if id != m.old && id != m.new { return Err(invalid("foreign current certificate")); }
    }
    if !already_new && !exists(&dying, false)? {
        if !current.as_ref().is_some_and(|ca| fingerprint(ca) == m.old) {
            return Err(invalid("old CA pair not available"));
        }
        fs::rename(&key, &dying)?;
        sync(&retired)?;
        sync(dir)?;
    } else if !already_new && exists(&key, false)? {
        let existing = PkiKey::load(&key)?;
        let successor = PkiKey::load(&next_dir.join("ca.key"))?;
        if existing.spki_der() != successor.spki_der()
            && !current.as_ref().is_some_and(|ca| fingerprint(ca) == m.old)
        {
            return Err(invalid("unexpected current key"));
        }
        if existing.spki_der() != successor.spki_der() { overwrite(&key)?; }
        fs::remove_file(&key)?;
        sync(dir)?;
    }
    stop(4)?;
    if !already_new && exists(&cert, false)? {
        if exists(&archive, false)? {
            fs::remove_file(&cert)?;
            sync(dir)?;
        } else {
            fs::rename(&cert, &archive)?;
            sync(&retired)?;
            sync(dir)?;
        }
    }
    if !exists(&archive, false)? { return Err(invalid("missing retired certificate")); }
    stop(5)?;
    if let Some(next) = next {
        next.save(dir)?;
        sync(dir)?;
        if fingerprint(&pair(dir)?) != m.new { return Err(invalid("promoted CA mismatch")); }
    }
    stop(6)?;
    if exists(&dying, false)? {
        overwrite(&dying)?;
        fs::remove_file(&dying)?;
        sync(&retired)?;
    }
    stop(7)?;
    if exists(&next_dir, true)? {
        for name in ["ca.key", "ca.crt"] {
            let path = next_dir.join(name);
            if exists(&path, false)? { fs::remove_file(path)?; sync(&next_dir)?; }
        }
        fs::remove_dir(&next_dir)?;
        sync(dir)?;
    }
    stop(8)?;
    fs::remove_file(dir.join("retire.json"))?;
    sync(dir)?;
    Ok(Outcome::Retired { fingerprint: m.old })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn setup() -> (tempfile::TempDir, Ca, Ca) {
        let temp = tempfile::tempdir().unwrap();
        let old = Ca::generate(1_800_000_000).unwrap();
        old.save(temp.path()).unwrap();
        let next = Ca::generate_next(1_800_000_001, &old).unwrap();
        next.save_next(temp.path()).unwrap();
        (temp, old, next)
    }

    #[test]
    fn lone_successor_key_is_recovered() {
        let (temp, _, next) = setup();
        let dir = temp.path();
        STOP.with(|s| s.set(5));
        assert!(retire(dir).is_err());
        STOP.with(|s| s.set(0));
        fs::copy(dir.join("next/ca.key"), dir.join("ca.key")).unwrap();
        assert!(matches!(recover(dir).unwrap(), Outcome::Retired { .. }));
        assert_eq!(pair(dir).unwrap().cert_der(), next.cert_der());
        assert_eq!(fs::metadata(dir.join("ca.key")).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn interrupted_cross_directory_renames_are_recovered() {
        let (temp, old, next) = setup();
        let dir = temp.path();
        STOP.with(|s| s.set(3));
        assert!(retire(dir).is_err());
        STOP.with(|s| s.set(0));
        let fingerprint = nova_pki::sha384_hex(old.cert_der());
        fs::copy(dir.join("ca.key"), dir.join("retired").join(format!("{fingerprint}.key.dying")))
            .unwrap();
        fs::copy(dir.join("ca.crt"), dir.join("retired").join(format!("{fingerprint}.crt")))
            .unwrap();
        assert!(matches!(recover(dir).unwrap(), Outcome::Retired { .. }));
        assert_eq!(pair(dir).unwrap().cert_der(), next.cert_der());
    }

    #[test]
    fn invalid_inputs_do_not_change_files() {
        for case in 0..6 {
            let (temp, old, _) = setup();
            let dir = temp.path();
            match case {
                0 => fs::write(dir.join("ca.crt"), b"invalid").unwrap(),
                1 => fs::write(dir.join("next/ca.crt"), b"invalid").unwrap(),
                2 => {
                    fs::remove_file(dir.join("next/ca.crt")).unwrap();
                    fs::remove_file(dir.join("next/ca.key")).unwrap();
                    old.save(&dir.join("next")).unwrap();
                }
                3 => { fs::remove_file(dir.join("next/ca.crt")).unwrap(); }
                4 => fs::write(dir.join("retire.json"), b"not json").unwrap(),
                5 => fs::write(dir.join("retire.json"), format!(
                    "{{\"old\":\"{}\",\"new\":\"{}\"}}", "a".repeat(96), "b".repeat(96)
                )).unwrap(),
                _ => unreachable!(),
            }
            fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
                fn visit(base: &Path, path: &Path, out: &mut Vec<(String, Vec<u8>)>) {
                    for entry in fs::read_dir(path).unwrap() {
                        let path = entry.unwrap().path();
                        let name = path.strip_prefix(base).unwrap().to_string_lossy().into_owned();
                        if path.is_dir() { out.push((name, Vec::new())); visit(base, &path, out); }
                        else { out.push((name, fs::read(path).unwrap())); }
                    }
                }
                let mut out = Vec::new();
                visit(dir, dir, &mut out);
                out.sort();
                out
            }
            let before = snapshot(dir);
            assert!(retire(dir).is_err(), "case {case}");
            assert_eq!(snapshot(dir), before, "case {case}");
        }
    }

    #[test]
    fn symlinked_inputs_are_refused() {
        for name in ["ca.crt", "ca.key", "next/ca.crt", "next/ca.key", "next"] {
            let (temp, _, _) = setup();
            let dir = temp.path();
            let path = dir.join(name);
            let moved = path.with_extension("original");
            fs::rename(&path, &moved).unwrap();
            symlink(&moved, &path).unwrap();
            assert!(retire(dir).is_err(), "{name}");
            assert!(fs::symlink_metadata(&path).unwrap().file_type().is_symlink());
        }
    }

    #[test]
    fn every_stop_is_completed_later() {
        for step in 1..=8 {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path();
            let old = Ca::generate(1_800_000_000).unwrap();
            old.save(dir).unwrap();
            let next = Ca::generate_next(1_800_000_001, &old).unwrap();
            next.save_next(dir).unwrap();
            let fingerprint = nova_pki::sha384_hex(old.cert_der());
            STOP.with(|s| s.set(step));
            assert!(retire(dir).is_err(), "step {step}");
            STOP.with(|s| s.set(0));
            if step <= 2 {
                assert_eq!(recover(dir).unwrap(), Outcome::NothingToDo);
                assert_eq!(pair(dir).unwrap().cert_der(), old.cert_der());
                assert_eq!(pair(&dir.join("next")).unwrap().cert_der(), next.cert_der());
                assert_eq!(retire(dir).unwrap(),
                    Outcome::Retired { fingerprint: fingerprint.clone() });
            } else {
                assert_eq!(recover(dir).unwrap(),
                    Outcome::Retired { fingerprint: fingerprint.clone() });
            }
            assert_eq!(pair(dir).unwrap().cert_der(), next.cert_der());
            assert!(dir.join("retired").join(format!("{fingerprint}.crt")).exists());
            assert!(!dir.join("retire.json").exists());
            assert!(!dir.join("next").exists());
            assert_eq!(retire(dir).unwrap(), Outcome::NothingToDo);
        }
    }
}
