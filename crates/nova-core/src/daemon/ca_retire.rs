//! Crash-safe promotion of a successor certificate authority.
//!
//! Durable-state recovery table (including crashes before directory sync):
//! marker absent: discard its temporary file; leave the pairs for a later retirement.
//! marker present: locate a complete successor in next, promoted, current, or split across the
//! current and promoted directories; refuse recovery if none is available.
//! archive incomplete: copy an available old certificate, or report its absence.
//! foreign current certificates and unidentifiable keys: refuse without changing files.
//! successor not current: stage and verify it before destroying current key material.
//! successor current: verify it, destroy the moved-aside key, record and finish cleanup.
//! next partially removed or absent: retain foreign entries and finish cleanup.
//! marker removed: the successor is durable and the record has succeeded.
//!
//! The caller serializes retirement against all other CA writers.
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

#[cfg(test)]
thread_local! { static FAIL_CERT_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

#[cfg(test)]
thread_local! { static SKIP_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

fn sync_file(file: &fs::File) -> Result<(), Error> {
    #[cfg(test)]
    if SKIP_SYNC.with(|skip| skip.get()) { return Ok(()); }
    file.sync_all()?;
    Ok(())
}

fn sync(dir: &Path) -> Result<(), Error> {
    #[cfg(test)]
    if SKIP_SYNC.with(|skip| skip.get()) { return Ok(()); }
    sync_file(&fs::File::open(dir)?)
}

fn read(path: &Path) -> Result<Vec<u8>, Error> {
    #[cfg(test)]
    if path.file_name().is_some_and(|name| name == "ca.crt")
        && path.parent().and_then(Path::file_name).is_some_and(|name| name != "next"
            && name != "promoted") && FAIL_CERT_READ.with(|fail| fail.replace(false))
    {
        return Err(std::io::Error::other("injected certificate read error").into());
    }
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

fn remove_marker_temp(dir: &Path) -> Result<(), Error> {
    let tmp = dir.join("retire.json.tmp");
    if exists(&tmp, false)? {
        fs::remove_file(tmp)?;
        sync(dir)?;
    }
    Ok(())
}

pub(crate) fn retire_at_start(
    state_dir: &Path, store: &crate::storage::Store, now: i64, synchronized: bool,
) -> Result<Outcome, Error> {
    let dir = state_dir.join("ca");
    let started = std::time::Instant::now();
    let _guard = loop {
        match super::server_cert::lock(state_dir, false) {
            Ok(guard) => break guard,
            Err(Error::RenewalBusy) => {
                let remaining = std::time::Duration::from_secs(1).saturating_sub(started.elapsed());
                if remaining.is_zero() || !exists(&dir.join("retire.json"), false)? {
                    eprintln!("CA retirement waits: certificate lock is busy");
                    return Ok(Outcome::NothingToDo);
                }
                std::thread::sleep(remaining.min(std::time::Duration::from_millis(20)));
            }
            Err(error) => return Err(error),
        }
    };
    let record = |old: &str| -> Result<(), Error> {
        let current = pair(&dir)?;
        let current_id = fingerprint(&current);
        let params = serde_json::json!({"fingerprint": old}).to_string();
        store.transaction(|store| {
            if !store.has_audit("ca.retired", &params)? {
                store.append_audit(&crate::storage::NewAuditEntry {
                    ts: now, actor: "core".into(), action: "ca.retired".into(),
                    target_node: None, params_json: params.clone(), outcome: "ok".into(),
                })?;
            }
            store.set_setting("ca.switch.agreed", "")?;
            store.set_setting("ca.retire.ready", "")?;
            store.conn.execute(
                "DELETE FROM trust_confirmations WHERE fingerprint = ?1", [&current_id],
            )?;
            Ok(())
        })?;
        Ok(())
    };
    if marker(&dir)?.is_some() { return recover(&dir, &record); }
    if !exists(&dir.join("next"), true)? { return Ok(Outcome::NothingToDo); }
    let current = pair(&dir)?;
    let (_, expiry) = nova_pki::cert_validity(current.cert_der())?;
    let mark = store.get_setting("ca.retire.ready")?;
    if synchronized && now < expiry {
        if mark.as_deref().is_some_and(|value| !value.is_empty()) {
            store.set_setting("ca.retire.ready", "")?;
        }
        return Ok(Outcome::NothingToDo);
    }
    let ready = !synchronized && mark.as_deref() == Some(fingerprint(&current).as_str());
    if now < expiry && !ready { return Ok(Outcome::NothingToDo); }
    if !ready {
        let reason = if !synchronized {
            Some("clock is not synchronized")
        } else {
            let last = store.latest_audit_time()?.unwrap_or(i64::MIN);
            let seen = store.get_setting("ca.switch.agreed")?.and_then(|value| {
                serde_json::from_str::<serde_json::Value>(&value).ok()
                    .and_then(|value| value.get("seen").and_then(|seen| seen.as_i64()))
            }).unwrap_or(i64::MIN);
            (now < last.max(seen)).then_some("clock is behind recorded time")
        };
        if let Some(reason) = reason {
            eprintln!("CA retirement waits: {reason}");
            return Ok(Outcome::NothingToDo);
        }
    }
    let next = pair(&dir.join("next"))?;
    let leaf = super::server_cert::load(state_dir)?;
    let key = PkiKey::load(&state_dir.join("server/server.key"))?;
    let verify_at = if ready {
        let (start, _) = nova_pki::cert_validity(&leaf.der)?;
        let (ca_start, _) = nova_pki::cert_validity(next.cert_der())?;
        start.max(ca_start)
    } else { now };
    if next.server_names_verified(&leaf.der, &key, verify_at, true).is_err() {
        eprintln!("CA retirement waits: server certificate is not signed by the successor");
        return Ok(Outcome::NothingToDo);
    }
    retire(&dir, &record)
}

pub(crate) fn mark_ready(
    state_dir: &Path, shared: &super::serve::Shared, leaf: &[u8], now: i64,
) -> Result<bool, Error> {
    let _guard = super::server_cert::lock(state_dir, false)?;
    let dir = state_dir.join("ca");
    if !exists(&dir.join("next"), true)? { return Ok(false); }
    let current = pair(&dir)?;
    if now < nova_pki::cert_validity(current.cert_der())?.1 { return Ok(false); }
    let next = pair(&dir.join("next"))?;
    let key = PkiKey::load(&state_dir.join("server/server.key"))?;
    if next.server_names_verified(leaf, &key, now, true).is_err() { return Ok(false); }
    let id = fingerprint(&current);
    let guard = shared.lock().map_err(|_| std::io::Error::other("store lock poisoned"))?;
    if guard.0.get_setting("ca.retire.ready")?.as_deref() != Some(id.as_str()) {
        guard.0.set_setting("ca.retire.ready", &id)?;
        return Ok(true);
    }
    Ok(false)
}

pub(crate) fn retire(
    dir: &Path, record: &dyn Fn(&str) -> Result<(), Error>,
) -> Result<Outcome, Error> {
    if !exists(dir, true)? { return Err(invalid("missing CA directory")); }
    remove_marker_temp(dir)?;
    if marker(dir)?.is_some() { return recover(dir, record); }
    let next_dir = dir.join("next");
    if !exists(&next_dir, true)? { return Ok(Outcome::NothingToDo); }
    let current = pair(dir)?;
    let next = pair(&next_dir)?;
    let old = fingerprint(&current);
    let new = fingerprint(&next);
    if old == new { return Err(invalid("identical CA pairs")); }
    stop(1)?;
    let retired = dir.join("retired");
    let made_retired = !exists(&retired, true)?;
    if made_retired {
        fs::DirBuilder::new().mode(0o700).create(&retired)?;
        sync(dir)?;
    }
    stop(2)?;
    let data = serde_json::to_vec(&Marker { old, new }).map_err(|_| invalid("marker encoding"))?;
    let tmp = dir.join("retire.json.tmp");
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32).open(&tmp)?;
    file.write_all(&data)?;
    sync_file(&file)?;
    fs::rename(&tmp, dir.join("retire.json"))?;
    sync(dir)?;
    stop(3)?;
    let marker = marker(dir)?.ok_or_else(|| invalid("missing retirement marker"))?;
    finish(dir, &marker, record)
}

fn remove_promoted(dir: &Path) -> Result<(), Error> {
    let promoted = dir.join("promoted");
    if !exists(&promoted, true)? { return Ok(()); }
    let entries = fs::read_dir(&promoted)?.collect::<Result<Vec<_>, _>>()?;
    for entry in &entries {
        if !fs::symlink_metadata(entry.path())?.file_type().is_file() {
            return Err(invalid("invalid promoted CA entry"));
        }
    }
    for entry in entries { fs::remove_file(entry.path())?; }
    sync(&promoted)?;
    fs::remove_dir(&promoted)?;
    sync(dir)
}

fn preserve_next_entries(next: &Path, retired: &Path, old: &str) -> Result<(), Error> {
    let mut entries = fs::read_dir(next)?.collect::<Result<Vec<_>, _>>()?;
    if entries.is_empty() { return Ok(()); }
    entries.sort_by_key(|entry| entry.file_name());
    let dest = retired.join(format!("next-{}", &old[..16]));
    if !exists(&dest, true)? {
        fs::DirBuilder::new().mode(0o700).create(&dest)?;
        sync(retired)?;
    }
    for entry in entries {
        let name = entry.file_name();
        let mut suffix = 0u64;
        loop {
            let mut candidate = name.clone();
            if suffix != 0 { candidate.push(format!("-{suffix}")); }
            let target = dest.join(candidate);
            match fs::symlink_metadata(&target) {
                Ok(_) => suffix = suffix.checked_add(1)
                    .ok_or_else(|| invalid("retired entry names exhausted"))?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    fs::rename(entry.path(), target)?;
                    sync(&dest)?;
                    sync(next)?;
                    stop(9)?;
                    break;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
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
    sync_file(&file)?;
    Ok(())
}

pub(crate) fn recover(
    dir: &Path, record: &dyn Fn(&str) -> Result<(), Error>,
) -> Result<Outcome, Error> {
    if !exists(dir, true)? { return Err(invalid("missing CA directory")); }
    let Some(m) = marker(dir)? else {
        remove_marker_temp(dir)?;
        return Ok(Outcome::NothingToDo);
    };
    finish(dir, &m, record)
}

fn optional_pair(dir: &Path) -> Result<Option<Ca>, Error> {
    if !exists(dir, true)? || !exists(&dir.join("ca.key"), false)?
        || !exists(&dir.join("ca.crt"), false)? { return Ok(None); }
    for name in ["ca.key", "ca.crt"] {
        let Some(bytes) = optional_bytes(&dir.join(name))? else { return Ok(None); };
        if std::str::from_utf8(&bytes).is_err() { return Ok(None); }
    }
    match Ca::load(dir) {
        Ok(ca) => Ok(Some(ca)),
        Err(nova_pki::Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(nova_pki::Error::Io(error)) => Err(error.into()),
        Err(_) => Ok(None),
    }
}

fn optional_fingerprint(path: &Path) -> Result<Option<String>, Error> {
    Ok(optional_bytes(path)?.and_then(|bytes| pem::parse(bytes).ok())
        .map(|cert| nova_pki::sha384_hex(cert.contents())))
}

fn optional_bytes(path: &Path) -> Result<Option<Vec<u8>>, Error> {
    if exists(path, false)? { Ok(Some(read(path)?)) } else { Ok(None) }
}

fn certificate(bytes: &[u8]) -> Option<(String, Vec<u8>)> {
    let pem = pem::parse(bytes).ok()?;
    let (_, cert) = x509_parser::parse_x509_certificate(pem.contents()).ok()?;
    Some((nova_pki::sha384_hex(pem.contents()), cert.public_key().raw.to_vec()))
}

fn private_key(bytes: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(bytes).ok()?;
    Some(PkiKey::from_pem(text).ok()?.spki_der())
}

fn pem_fragment(bytes: &[u8], begin: &[u8], end: &[u8]) -> bool {
    if begin.starts_with(bytes) { return true; }
    if !bytes.starts_with(begin) || !bytes.iter().all(pem_character) { return false; }
    !bytes.split(|byte| *byte == b'\n').any(|line| {
        line.strip_suffix(b"\r").unwrap_or(line) == end
    })
}

fn pem_character(byte: &u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=' | b'-' | b' ' | b'\n' | b'\r')
}

fn ours(bytes: &[u8], old: Option<&[u8]>, successor: &[u8], max_len: usize) -> bool {
    if bytes.is_empty() { return true; }
    if let Some(key) = private_key(bytes) {
        return key == successor || old == Some(key.as_slice());
    }
    if pem_fragment(bytes, b"-----BEGIN PRIVATE KEY-----", b"-----END PRIVATE KEY-----") {
        return true;
    }
    let zeros = bytes.iter().take_while(|byte| **byte == 0).count();
    if zeros == 0 { return false; }
    if zeros == bytes.len() { return true; }
    if bytes.len() > max_len { return false; }
    // overwrite() may stop at any byte, leaving a suffix of the PEM file after the zeroes.
    bytes[zeros..].iter().all(pem_character)
}

/// Completes a decided retirement from any state of the files. Needs only the successor.
fn finish(
    dir: &Path, m: &Marker, record: &dyn Fn(&str) -> Result<(), Error>,
) -> Result<Outcome, Error> {
    let next = dir.join("next");
    let promoted = dir.join("promoted");
    let retired = dir.join("retired");
    if !exists(&retired, true)? { return Err(invalid("missing retired directory")); }
    let archive = retired.join(format!("{}.crt", m.old));
    let archive_tmp = retired.join(format!("{}.crt.tmp", m.old));
    let dying = dir.join(format!("{}.key.dying", m.old));
    for path in [&dir.join("ca.key"), &dir.join("ca.crt"), &dying, &archive, &archive_tmp,
        &dir.join("retire.json.tmp")] {
        exists(path, false)?;
    }
    exists(&retired.join(format!("next-{}", &m.old[..16])), true)?;
    for folder in [&next, &promoted] {
        if exists(folder, true)? {
            for name in ["ca.key", "ca.crt"] { exists(&folder.join(name), false)?; }
        }
    }
    if exists(&promoted, true)? {
        exists(&promoted.join("old.crt"), false)?;
        for entry in fs::read_dir(&promoted)? {
            let entry = entry?;
            if !["ca.key", "ca.crt", "old.crt"].iter().any(|name| entry.file_name() == *name) {
                return Err(invalid("unknown promoted CA entry"));
            }
            exists(&entry.path(), false)?;
        }
    }
    if optional_pair(&promoted)?.is_some_and(|ca| {
        let id = fingerprint(&ca);
        id != m.old && id != m.new
    }) {
        return Err(invalid("foreign promoted CA pair"));
    }
    if optional_fingerprint(&archive)?.is_some_and(|id| id != m.old) {
        return Err(invalid("foreign archived certificate"));
    }
    let current_cert = optional_bytes(&dir.join("ca.crt"))?;
    let parsed_current = current_cert.as_deref().and_then(certificate);
    if let Some(bytes) = current_cert.as_deref() {
        let known = parsed_current.as_ref().is_some_and(|(id, _)| id == &m.old || id == &m.new);
        if !known && !pem_fragment(
            bytes, b"-----BEGIN CERTIFICATE-----", b"-----END CERTIFICATE-----",
        ) {
            return Err(invalid("foreign current CA certificate"));
        }
    }
    let mut old_cert = None;
    for path in [&dir.join("ca.crt"), &promoted.join("old.crt"), &archive] {
        if let Some(bytes) = optional_bytes(path)? {
            if certificate(&bytes).is_some_and(|(id, _)| id == m.old) {
                old_cert = Some(bytes);
                break;
            }
        }
    }
    let current = optional_pair(dir)?;
    let already_new = current.as_ref().is_some_and(|ca| fingerprint(ca) == m.new);
    let mut source = None;
    for folder in [&next, &promoted, &dir.to_path_buf()] {
        if optional_pair(folder)?.is_some_and(|ca| fingerprint(&ca) == m.new) {
            source = Some((read(&folder.join("ca.key"))?, read(&folder.join("ca.crt"))?));
            break;
        }
    }
    if source.is_none() {
        for (key_dir, cert_dir) in [(dir, promoted.as_path()), (promoted.as_path(), dir)] {
            let key = key_dir.join("ca.key");
            let cert = cert_dir.join("ca.crt");
            if exists(&key, false)? && exists(&cert, false)?
                && optional_fingerprint(&cert)?.is_some_and(|id| id == m.new)
            {
                let key_data = read(&key)?;
                let cert_data = read(&cert)?;
                let matches = private_key(&key_data).zip(certificate(&cert_data))
                    .is_some_and(|(key, (_, public))| key == public);
                if matches {
                    source = Some((read(&key)?, read(&cert)?));
                    break;
                }
            }
        }
    }
    let (key_bytes, cert_bytes) = source.ok_or_else(|| invalid("successor CA pair not available"))?;

    let successor_public = certificate(&cert_bytes)
        .ok_or_else(|| invalid("invalid successor certificate"))?.1;
    let old_public = old_cert.as_deref().and_then(certificate).map(|(_, key)| key);
    for path in [&dir.join("ca.key"), &dying] {
        if let Some(bytes) = optional_bytes(path)? {
            if !ours(&bytes, old_public.as_deref(), &successor_public, key_bytes.len()) {
                return Err(invalid("foreign or unidentifiable current CA key"));
            }
        }
    }
    if !optional_fingerprint(&archive)?.is_some_and(|id| id == m.old) {
        if exists(&archive_tmp, false)? { fs::remove_file(&archive_tmp)?; }
        if let Some(bytes) = old_cert {
            let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o644)
                .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32).open(&archive_tmp)?;
            file.write_all(&bytes)?;
            sync_file(&file)?;
            fs::rename(&archive_tmp, &archive)?;
        } else {
            if exists(&archive, false)? { fs::remove_file(&archive)?; }
            eprintln!("CA retirement: old certificate unavailable");
        }
        sync(&retired)?;
    }

    if !already_new {
        let staged = optional_pair(&promoted)?.is_some_and(|ca| fingerprint(&ca) == m.new);
        if !staged {
            if !exists(&promoted, true)? {
                fs::DirBuilder::new().mode(0o700).create(&promoted)?;
                sync(dir)?;
            }
            for (name, bytes, mode) in [
                ("ca.key", key_bytes.as_slice(), 0o600),
                ("ca.crt", cert_bytes.as_slice(), 0o644),
            ] {
                let path = promoted.join(name);
                if exists(&path, false)? {
                    if read(&path)? == bytes { continue; }
                    fs::remove_file(&path)?;
                }
                let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(mode)
                    .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32).open(path)?;
                #[cfg(test)]
                if name == "ca.key" && STOP.with(|stop| stop.get() == 10) {
                    file.write_all(b"partial staged key")?;
                    sync_file(&file)?;
                    stop(10)?;
                }
                file.write_all(bytes)?;
                sync_file(&file)?;
            }
            sync(&promoted)?;
        }
        if fingerprint(&pair(&promoted)?) != m.new {
            return Err(invalid("promoted CA mismatch"));
        }
        let key = dir.join("ca.key");
        if exists(&key, false)? {
            if !exists(&dying, false)? {
                fs::rename(&key, &dying)?;
            } else {
                overwrite(&key)?;
                fs::remove_file(&key)?;
            }
            sync(dir)?;
        }
        stop(4)?;
        let cert = dir.join("ca.crt");
        if exists(&cert, false)? { fs::remove_file(cert)?; sync(dir)?; }
        stop(5)?;
        for name in ["ca.key", "ca.crt"] {
            fs::rename(promoted.join(name), dir.join(name))?;
            sync(&promoted)?;
            sync(dir)?;
        }
        if fingerprint(&pair(dir)?) != m.new { return Err(invalid("promoted CA mismatch")); }
    } else {
        stop(4)?;
        stop(5)?;
    }
    stop(6)?;
    if exists(&dying, false)? {
        overwrite(&dying)?;
        fs::remove_file(&dying)?;
        sync(dir)?;
    }
    stop(7)?;
    record(&m.old)?;
    if exists(&next, true)? {
        for (name, expected) in [("ca.key", key_bytes.as_slice()),
            ("ca.crt", cert_bytes.as_slice())] {
            let path = next.join(name);
            if exists(&path, false)? && read(&path)? == expected {
                fs::remove_file(path)?;
                sync(&next)?;
            }
        }
        preserve_next_entries(&next, &retired, &m.old)?;
        fs::remove_dir(&next)?;
        sync(dir)?;
    }
    stop(8)?;
    remove_promoted(dir)?;
    remove_marker_temp(dir)?;
    fs::remove_file(dir.join("retire.json"))?;
    sync(dir)?;
    Ok(Outcome::Retired { fingerprint: m.old.clone() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{ffi::OsStrExt, fs::{symlink, PermissionsExt}};

    fn retire(dir: &Path) -> Result<Outcome, Error> { super::retire(dir, &|_| Ok(())) }
    fn recover(dir: &Path) -> Result<Outcome, Error> { super::recover(dir, &|_| Ok(())) }

    fn snapshot(dir: &Path) -> Vec<(Vec<u8>, u32, Vec<u8>)> {
        fn visit(base: &Path, path: &Path, out: &mut Vec<(Vec<u8>, u32, Vec<u8>)>) {
            for entry in fs::read_dir(path).unwrap() {
                let path = entry.unwrap().path();
                let meta = fs::symlink_metadata(&path).unwrap();
                let name = path.strip_prefix(base).unwrap().as_os_str().as_bytes().to_vec();
                let bytes = if meta.file_type().is_symlink() {
                    fs::read_link(&path).unwrap().as_os_str().as_bytes().to_vec()
                } else if meta.is_file() { fs::read(&path).unwrap() } else { Vec::new() };
                use std::os::unix::fs::MetadataExt;
                out.push((name, meta.mode(), bytes));
                if meta.is_dir() { visit(base, &path, out); }
            }
        }
        let mut out = Vec::new();
        visit(dir, dir, &mut out);
        out.sort();
        out
    }

    fn setup() -> (tempfile::TempDir, Ca, Ca) {
        let temp = tempfile::tempdir().unwrap();
        let old = Ca::generate(1_800_000_000).unwrap();
        old.save(temp.path()).unwrap();
        let next = Ca::generate_next(1_800_000_001, &old).unwrap();
        next.save_next(temp.path()).unwrap();
        (temp, old, next)
    }

    #[test]
    fn certificate_read_error_is_retried() {
        let (temp, old, next) = setup();
        let dir = temp.path();
        STOP.with(|s| s.set(3));
        assert!(retire(dir).is_err());
        STOP.with(|s| s.set(0));
        let before = snapshot(dir);
        let old_cert = fs::read(dir.join("ca.crt")).unwrap();
        FAIL_CERT_READ.with(|fail| fail.set(true));
        assert!(recover(dir).is_err());
        assert_eq!(snapshot(dir), before);
        assert!(matches!(recover(dir).unwrap(), Outcome::Retired { .. }));
        assert_eq!(pair(dir).unwrap().cert_der(), next.cert_der());
        assert_eq!(fs::read(dir.join("retired").join(format!("{}.crt", fingerprint(&old))))
            .unwrap(), old_cert);
        assert!(!dir.join("retire.json").exists());
    }

    #[test]
    fn unknown_material_is_never_replaced() {
        let inputs: &[&[u8]] = &[
            b"-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n",
            b"-----BEGIN OTHER-----\nAAAA\n-----END OTHER-----\n",
            b"\x30\x82\xff\x01", b"not a PEM file", b"\0\xff\x80",
            b"-----BEGIN PRIVATE KEY-----\n\xff", b"-----BEGIN CERTIFICATE-----\n\xff",
        ];
        let mut failures = Vec::new();
        for (case, input) in inputs.iter().enumerate() {
            for name in ["ca.key", "ca.crt", "dying"] {
                let (temp, old, _) = setup();
                let dir = temp.path();
                STOP.with(|s| s.set(3));
                assert!(retire(dir).is_err());
                STOP.with(|s| s.set(0));
                let path = if name == "dying" {
                    dir.join(format!("{}.key.dying", fingerprint(&old)))
                } else { dir.join(name) };
                fs::write(path, input).unwrap();
                let before = snapshot(dir);
                let result = recover(dir);
                if result.is_ok() || snapshot(dir) != before {
                    failures.push(format!("{name} case {case}: {result:?}"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn oversized_zero_prefixed_tail_is_untouched() {
        for name in ["ca.key", "dying"] {
            let (temp, old, _) = setup();
            let dir = temp.path();
            STOP.with(|s| s.set(3));
            assert!(retire(dir).is_err());
            STOP.with(|s| s.set(0));
            let path = if name == "dying" {
                dir.join(format!("{}.key.dying", fingerprint(&old)))
            } else { dir.join(name) };
            let mut bytes = vec![b'A'; fs::metadata(dir.join("next/ca.key")).unwrap().len()
                as usize + 1];
            bytes[0] = 0;
            fs::write(path, bytes).unwrap();
            let before = snapshot(dir);
            assert!(recover(dir).is_err(), "{name}");
            assert_eq!(snapshot(dir), before, "{name}");
        }
    }

    #[test]
    fn interrupted_key_overwrites_complete() {
        for name in ["ca.key", "dying"] {
            for cut in 0..4 {
                let (temp, old, next) = setup();
                let dir = temp.path();
                STOP.with(|s| s.set(if name == "dying" { 4 } else { 3 }));
                assert!(retire(dir).is_err());
                STOP.with(|s| s.set(0));
                let path = if name == "dying" {
                    dir.join(format!("{}.key.dying", fingerprint(&old)))
                } else {
                    fs::copy(dir.join("ca.key"),
                        dir.join(format!("{}.key.dying", fingerprint(&old)))).unwrap();
                    dir.join("ca.key")
                };
                let mut bytes = fs::read(&path).unwrap();
                let n = match cut { 0 => 0, 1 => 1, 2 => bytes.len() / 2, _ => bytes.len() };
                bytes[..n].fill(0);
                fs::write(&path, bytes).unwrap();
                assert!(matches!(recover(dir).unwrap(), Outcome::Retired { .. }), "{name} {cut}");
                assert_eq!(pair(dir).unwrap().cert_der(), next.cert_der());
                assert!(!dir.join("retire.json").exists());
            }
        }
    }

    #[test]
    fn foreign_current_material_is_untouched() {
        for case in 0..7 {
            let (temp, old, _) = setup();
            let dir = temp.path();
            STOP.with(|s| s.set(3));
            assert!(retire(dir).is_err());
            STOP.with(|s| s.set(0));
            let foreign_dir = tempfile::tempdir().unwrap();
            Ca::generate(1_800_000_100).unwrap().save(foreign_dir.path()).unwrap();
            let foreign_key = fs::read(foreign_dir.path().join("ca.key")).unwrap();
            let foreign_cert = fs::read(foreign_dir.path().join("ca.crt")).unwrap();
            match case {
                0..=3 => {
                    fs::write(dir.join("ca.key"), &foreign_key).unwrap();
                    match case {
                        0 => fs::remove_file(dir.join("ca.crt")).unwrap(),
                        2 => { fs::copy(dir.join("next/ca.crt"), dir.join("ca.crt")).unwrap(); }
                        3 => fs::write(dir.join("ca.crt"), &foreign_cert[..64]).unwrap(),
                        _ => (),
                    }
                }
                4 | 5 => {
                    fs::write(dir.join("ca.crt"), &foreign_cert).unwrap();
                    if case == 4 { fs::remove_file(dir.join("ca.key")).unwrap(); }
                }
                6 => fs::write(dir.join(format!("{}.key.dying", fingerprint(&old))),
                    &foreign_key).unwrap(),
                _ => unreachable!(),
            }
            let before = snapshot(dir);
            assert!(recover(dir).is_err(), "case {case}");
            assert_eq!(snapshot(dir), before, "case {case}");
        }
    }

    #[test]
    fn every_file_state_with_a_marker_is_completed() {
        // This enumerates logical file states, not crash durability; other tests retain fsyncs.
        let (source, old, next) = setup();
        let old_id = fingerprint(&old);
        let new_id = fingerprint(&next);
        let old_key = fs::read(source.path().join("ca.key")).unwrap();
        let old_cert = fs::read(source.path().join("ca.crt")).unwrap();
        let new_key = fs::read(source.path().join("next/ca.key")).unwrap();
        let new_cert = fs::read(source.path().join("next/ca.crt")).unwrap();
        let marker = serde_json::to_vec(&Marker { old: old_id.clone(), new: new_id }).unwrap();
        let next_der = next.cert_der().to_vec();
        let write = |path: &Path, state: usize, old: &[u8], new: &[u8]| {
            let bytes = match state {
                0 => return,
                1 => &[][..],
                2 => &new[..new.len() / 2],
                3 => old,
                4 => new,
                _ => unreachable!(),
            };
            fs::write(path, bytes).unwrap();
        };
        let (count, refused_count, failures) = std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for key in [0, 1, 2, 3, 4] {
                let (old_id, old_key, old_cert, new_key, new_cert, marker, next_der) =
                    (&old_id, &old_key, &old_cert, &new_key, &new_cert, &marker, &next_der);
                workers.push(scope.spawn(move || {
                    SKIP_SYNC.with(|skip| skip.set(true));
                    let mut failures = Vec::new();
                    let mut count = 0;
                    let mut refused_count = 0;
            for cert in [0, 1, 2, 3, 4] {
                for dying in [0, 2, 3] {
                    for staged in 0..65 {
                        for archive in [0, 2, 3] {
                            let (sk, sc, so) = if staged == 0 { (0, 0, 0) } else {
                                let n = staged - 1;
                                ([0, 1, 2, 4][n / 16], [0, 1, 2, 4][n / 4 % 4],
                                    [0, 1, 2, 3][n % 4])
                            };
                            for has_next in [true, false] {
                            // Without a complete successor, recovery must refuse, not complete.
                            if !has_next && (sk != 4 || sc != 4) && (key != 4 || cert != 4) {
                                continue;
                            }
                            count += 1;
                            let state = format!("key={key} cert={cert} dying={dying} \
                                staged={staged} archive={archive} next={has_next}");
                            let temp = tempfile::tempdir().unwrap();
                            let dir = temp.path();
                            if has_next {
                                fs::create_dir(dir.join("next")).unwrap();
                                fs::write(dir.join("next/ca.key"), &new_key).unwrap();
                                fs::write(dir.join("next/ca.crt"), &new_cert).unwrap();
                            }
                            fs::create_dir(dir.join("retired")).unwrap();
                            fs::write(dir.join("retire.json"), &marker).unwrap();
                            write(&dir.join("ca.key"), key, &old_key, &new_key);
                            write(&dir.join("ca.crt"), cert, &old_cert, &new_cert);
                            let mut half_dying = old_key.clone();
                            half_dying[..old_key.len() / 2].fill(0);
                            let dying_path = dir.join(format!("{old_id}.key.dying"));
                            match dying {
                                2 => fs::write(&dying_path, &half_dying).unwrap(),
                                _ => write(&dying_path, dying, &old_key, &half_dying),
                            }
                            if staged != 0 {
                                fs::create_dir(dir.join("promoted")).unwrap();
                                write(&dir.join("promoted/ca.key"), sk, &old_key, &new_key);
                                write(&dir.join("promoted/ca.crt"), sc, &old_cert, &new_cert);
                                write(&dir.join("promoted/old.crt"), so, &old_cert, &old_cert);
                            }
                            let archived = dir.join("retired").join(format!("{old_id}.crt"));
                            write(&archived, archive, &old_cert, &old_cert);
                            let calls = std::cell::Cell::new(0);
                            let record = |id: &str| {
                                assert_eq!(id, old_id);
                                calls.set(calls.get() + 1);
                                Ok(())
                            };
                            // The old certificate is archived before removal, so a power cut
                            // alone cannot create these unidentifiable old-key states.
                            let refused = cert != 3 && so != 3 && archive != 3
                                && (key == 3 || dying == 3);
                            let before = refused.then(|| snapshot(dir));
                            let result = super::recover(dir, &record);
                            if refused {
                                refused_count += 1;
                                if result.is_ok() || Some(snapshot(dir)) != before || calls.get() != 0 {
                                    failures.push(format!("{state}: refusal changed files: {result:?}"));
                                }
                                continue;
                            }
                            let error = if !matches!(result, Ok(Outcome::Retired { .. })) {
                                Some(format!("recovery: {result:?}"))
                            } else if pair(dir).is_err_and(|_| true)
                                || pair(dir).is_ok_and(|ca| ca.cert_der() != next_der) {
                                Some("current pair".into())
                            } else if snapshot(dir).iter().any(|(_, _, bytes)| {
                                bytes.windows(old_key.len()).any(|window| window == old_key)
                            }) {
                                Some("old key retained".into())
                            } else if dir.join("retire.json").exists()
                                || dir.join("promoted").exists() || dir.join("next").exists() {
                                Some("cleanup incomplete".into())
                            } else if (cert == 3 || so == 3 || archive == 3)
                                && fs::read(&archived).ok().as_deref() != Some(old_cert.as_slice()) {
                                Some("old certificate not archived".into())
                            } else if calls.get() != 1 {
                                Some(format!("record calls: {}", calls.get()))
                            } else if !matches!(
                                super::recover(dir, &record), Ok(Outcome::NothingToDo)
                            ) {
                                Some("second recovery".into())
                            } else { None };
                            if let Some(error) = error {
                                failures.push(format!("{state}: {error}"));
                            }
                            }
                        }
                    }
                }
            }
                    (count, refused_count, failures)
                }));
            }
            let mut count = 0;
            let mut refused_count = 0;
            let mut failures = Vec::new();
            for worker in workers {
                let (worker_count, worker_refused, worker_failures) = worker.join().unwrap();
                count += worker_count;
                refused_count += worker_refused;
                failures.extend(worker_failures);
            }
            (count, refused_count, failures)
        });
        println!("retirement file states: {count}; refused: {refused_count}; failures: {}",
            failures.len());
        assert!(count >= 3000 && failures.is_empty(),
            "{count} states, {} failures; first ten:\n{}", failures.len(),
            failures.iter().take(10).cloned().collect::<Vec<_>>().join("\n"));
    }

    #[test]
    fn recovery_completes_split_successor_with_or_without_next() {
        let (source, old, next) = setup();
        let old_key = fs::read(source.path().join("ca.key")).unwrap();
        let old_cert = fs::read(source.path().join("ca.crt")).unwrap();
        let new_key = fs::read(source.path().join("next/ca.key")).unwrap();
        let new_cert = fs::read(source.path().join("next/ca.crt")).unwrap();
        let old_id = fingerprint(&old);
        let marker = serde_json::to_vec(&Marker {
            old: old_id.clone(), new: fingerprint(&next),
        }).unwrap();
        let mut failures = Vec::new();
        for key_in_current in [true, false] {
            for has_next in [true, false] {
                let temp = tempfile::tempdir().unwrap();
                let dir = temp.path();
                let promoted = dir.join("promoted");
                let retired = dir.join("retired");
                fs::create_dir(&promoted).unwrap();
                fs::create_dir(&retired).unwrap();
                fs::write(dir.join("retire.json"), &marker).unwrap();
                fs::write(retired.join(format!("{old_id}.crt")), &old_cert).unwrap();
                if has_next {
                    fs::create_dir(dir.join("next")).unwrap();
                    fs::write(dir.join("next/ca.key"), &new_key).unwrap();
                    fs::write(dir.join("next/ca.crt"), &new_cert).unwrap();
                }
                let (key_dir, cert_dir) = if key_in_current { (dir, promoted.as_path()) }
                    else { (promoted.as_path(), dir) };
                fs::write(key_dir.join("ca.key"), &new_key).unwrap();
                fs::write(cert_dir.join("ca.crt"), &new_cert).unwrap();
                let calls = std::cell::Cell::new(0);
                let record = |id: &str| {
                    assert_eq!(id, old_id);
                    calls.set(calls.get() + 1);
                    Ok(())
                };
                let result = super::recover(dir, &record);
                if !matches!(result, Ok(Outcome::Retired { .. }))
                    || !pair(dir).is_ok_and(|ca| ca.cert_der() == next.cert_der())
                    || calls.get() != 1 || dir.join("retire.json").exists()
                    || dir.join("promoted").exists() || dir.join("next").exists()
                    || snapshot(dir).iter().any(|(_, _, bytes)| {
                        bytes.windows(old_key.len()).any(|window| window == old_key)
                    })
                    || !matches!(super::recover(dir, &record), Ok(Outcome::NothingToDo))
                {
                    failures.push(format!("key_in_current={key_in_current} \
                        next={has_next}: {result:?}"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn recovery_without_a_successor_does_not_change_anything() {
        let (temp, old, next) = setup();
        let dir = temp.path();
        fs::remove_file(dir.join("next/ca.key")).unwrap();
        fs::create_dir(dir.join("retired")).unwrap();
        fs::write(dir.join("retire.json"), serde_json::to_vec(&Marker {
            old: fingerprint(&old), new: fingerprint(&next),
        }).unwrap()).unwrap();
        fs::write(dir.join("retire.json.tmp"), b"partial").unwrap();
        let before = snapshot(dir);
        assert!(super::recover(dir, &|_| panic!("unexpected record")).is_err());
        assert!(snapshot(dir) == before, "rejected recovery changed files");
    }

    #[test]
    fn recovery_refuses_a_foreign_current_pair_without_changes() {
        let (temp, old, _) = setup();
        let dir = temp.path();
        let successor = pair(&dir.join("next")).unwrap();
        let foreign = Ca::generate_next(1_800_000_100, &old).unwrap();
        fs::remove_file(dir.join("ca.key")).unwrap();
        fs::remove_file(dir.join("ca.crt")).unwrap();
        foreign.save(dir).unwrap();
        fs::create_dir(dir.join("retired")).unwrap();
        fs::write(dir.join("retire.json"), serde_json::to_vec(&Marker {
            old: fingerprint(&old), new: fingerprint(&successor),
        }).unwrap()).unwrap();
        let before = snapshot(dir);
        assert!(super::recover(dir, &|_| panic!("unexpected record")).is_err());
        assert!(snapshot(dir) == before, "foreign recovery changed files");
    }

    #[test]
    fn startup_busy_lock_is_bounded_and_recovers() {
        use std::time::{Duration, Instant};
        for (marked, release_during_wait) in [(false, false), (true, false), (true, true)] {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join("core");
            let now = chrono::Utc::now().timestamp();
            super::super::init::init(&dir, &["127.0.0.1".into()], now).unwrap();
            let old = pair(&dir.join("ca")).unwrap();
            let next = Ca::generate_next(now, &old).unwrap();
            next.save_next(&dir.join("ca")).unwrap();
            if marked {
                STOP.with(|s| s.set(3));
                assert!(retire(&dir.join("ca")).is_err());
                STOP.with(|s| s.set(0));
            }
            let store = crate::storage::Store::open(dir.join("core.db")).unwrap();
            let lock = super::super::server_cert::lock(&dir, false).unwrap();
            let before_ca = snapshot(&dir.join("ca"));
            let before_server = snapshot(&dir.join("server"));
            let audits = store.list_audit().unwrap().len();
            let mut held = Some(lock);
            let releaser = if release_during_wait {
                let lock = held.take().unwrap();
                Some(std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(150));
                    drop(lock);
                }))
            } else { None };
            let started = Instant::now();
            let result = super::retire_at_start(&dir, &store, now, true).unwrap();
            let elapsed = started.elapsed();
            assert!(elapsed < Duration::from_secs(2), "waited {elapsed:?}");
            if release_during_wait {
                assert!(matches!(result, Outcome::Retired { .. }));
                releaser.unwrap().join().unwrap();
            } else {
                assert_eq!(result, Outcome::NothingToDo);
                if !marked { assert!(elapsed < Duration::from_millis(500), "waited {elapsed:?}"); }
                assert_eq!(snapshot(&dir.join("ca")), before_ca);
                assert_eq!(snapshot(&dir.join("server")), before_server);
                assert_eq!(store.list_audit().unwrap().len(), audits);
                drop(held);
                if marked {
                    assert!(matches!(super::retire_at_start(&dir, &store, now, true).unwrap(),
                        Outcome::Retired { .. }));
                }
            }
        }
    }

    #[test]
    fn retirement_refuses_old_signed_leaf_and_future_seen_without_changes() {
        for old_leaf in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join("core");
            let now = chrono::Utc::now().timestamp();
            super::super::init::init(&dir, &["127.0.0.1".into()],
                now - (10 * 365 - 1) * 86_400).unwrap();
            let old = pair(&dir.join("ca")).unwrap();
            let expiry = nova_pki::cert_validity(old.cert_der()).unwrap().1;
            let next = Ca::generate_next(now, &old).unwrap();
            next.save_next(&dir.join("ca")).unwrap();
            let store = crate::storage::Store::open(dir.join("core.db")).unwrap();
            if !old_leaf {
                super::super::server_cert::switch_server_cert(&dir, now).unwrap();
                store.set_setting("ca.switch.agreed",
                    &serde_json::json!({"seen": expiry + 100}).to_string()).unwrap();
            }
            drop(super::super::server_cert::lock(&dir, true).unwrap());
            let before_ca = snapshot(&dir.join("ca"));
            let before_server = snapshot(&dir.join("server"));
            let audits = store.list_audit().unwrap().len();
            assert_eq!(super::retire_at_start(&dir, &store, expiry + 1, true).unwrap(),
                Outcome::NothingToDo);
            assert_eq!(snapshot(&dir.join("ca")), before_ca);
            assert_eq!(snapshot(&dir.join("server")), before_server);
            assert_eq!(store.list_audit().unwrap().len(), audits);
        }
    }

    #[test]
    fn staging_write_failure_keeps_both_authorities_unchanged() {
        let (temp, old, next) = setup();
        let dir = temp.path();
        let current_before = (fs::read(dir.join("ca.key")).unwrap(),
            fs::read(dir.join("ca.crt")).unwrap());
        let next_before = snapshot(&dir.join("next"));
        STOP.with(|s| s.set(10));
        assert!(retire(dir).is_err());
        STOP.with(|s| s.set(0));
        assert_eq!(current_before, (fs::read(dir.join("ca.key")).unwrap(),
            fs::read(dir.join("ca.crt")).unwrap()));
        assert_eq!(snapshot(&dir.join("next")), next_before);
        assert!(dir.join("retire.json").exists());
        assert_eq!(pair(dir).unwrap().cert_der(), old.cert_der());
        assert_eq!(pair(&dir.join("next")).unwrap().cert_der(), next.cert_der());
        assert!(matches!(recover(dir).unwrap(), Outcome::Retired { .. }));
    }

    #[tokio::test]
    async fn startup_survives_injected_staging_write_failure() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("core");
        let now = chrono::Utc::now().timestamp();
        super::super::init::init(&dir, &["127.0.0.1".into()],
            now - (10 * 365 - 1) * 86_400).unwrap();
        let old = pair(&dir.join("ca")).unwrap();
        let (_, expiry) = nova_pki::cert_validity(old.cert_der()).unwrap();
        let next = Ca::generate_next(now, &old).unwrap();
        next.save_next(&dir.join("ca")).unwrap();
        super::super::server_cert::switch_server_cert(&dir, now).unwrap();
        let store = crate::storage::Store::open(dir.join("core.db")).unwrap();
        let key = PkiKey::generate().unwrap();
        let issued = next.issue_client(
            &key.csr_der().unwrap(), "peer", nova_pki::Role::Node, expiry + 1,
        ).unwrap();
        store.insert_node(&crate::storage::Node {
            id: "peer".into(), display_name: "peer".into(), parent_id: None, os: "linux".into(),
            user: "user".into(), host: "host".into(), fingerprint: key.spki_fingerprint(),
            role: crate::storage::Role::Node, status: crate::storage::NodeStatus::Offline,
            bound_at: now, last_seen: None, client_version: None, inventory_json: None,
        }).unwrap();
        store.insert_certificate(&crate::storage::Certificate {
            serial: issued.serial, node_id: "peer".into(), role: crate::storage::Role::Node,
            fingerprint: issued.fingerprint, bundle_sent_at: Some(now),
            not_before: issued.not_before, not_after: issued.not_after, revoked_at: None,
            revoke_reason: None,
        }).unwrap();
        let config = || super::super::serve::Config {
            state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap(),
        };
        let clock = std::sync::Arc::new(move || (expiry + 1, std::time::Duration::ZERO));
        STOP.with(|stop| stop.set(10));
        let server = super::super::serve::start_with_server_cert_clocks_and_sync(
            config(), clock.clone(), std::sync::Arc::new(|| true),
            std::time::Duration::from_secs(60),
        ).await.unwrap();
        STOP.with(|stop| stop.set(0));
        assert_eq!(pair(&dir.join("ca")).unwrap().cert_der(), old.cert_der());
        assert!(dir.join("ca/retire.json").exists());
        assert_eq!(pair(&dir.join("ca/next")).unwrap().cert_der(), next.cert_der());
        let tls = nova_pki::client_config(next.cert_der(), vec![issued.der.into()], &key).unwrap();
        let dialer = nova_link::Dialer::new(server.local_addr.to_string(), "127.0.0.1",
            std::sync::Arc::new(tls), nova_link::Config::new("peer"));
        let hello = nova_proto::Hello {
            node_id: "peer".into(), client_version: "test".into(), protocol_version: 1,
            protocol_minor: 17, os: "linux".into(), child_nodes: vec![], app: None,
            capabilities: None,
        };
        assert!(dialer.connect(&hello, Some(1)).await.is_ok());
        server.shutdown().await;
        let restarted = super::super::serve::start_with_server_cert_clocks_and_sync(
            config(), clock, std::sync::Arc::new(|| true), std::time::Duration::from_secs(60),
        ).await.unwrap();
        assert_eq!(pair(&dir.join("ca")).unwrap().cert_der(), next.cert_der());
        restarted.shutdown().await;
    }

    #[test]
    fn failed_record_preserves_marker_for_retry() {
        let (temp, old, next) = setup();
        let dir = temp.path();
        let old_id = fingerprint(&old);
        assert!(super::retire(dir, &|_| Err(std::io::Error::other("audit failed").into()))
            .is_err());
        assert!(dir.join("retire.json").exists());
        assert_eq!(pair(dir).unwrap().cert_der(), next.cert_der());
        assert_eq!(super::recover(dir, &|id| { assert_eq!(id, old_id); Ok(()) }).unwrap(),
            Outcome::Retired { fingerprint: old_id });
        assert!(!dir.join("retire.json").exists());
    }

    #[test]
    fn leftover_marker_temporary_file_is_retried() {
        let (temp, _, next) = setup();
        let dir = temp.path();
        fs::write(dir.join("retire.json.tmp"), b"partial").unwrap();
        assert_eq!(recover(dir).unwrap(), Outcome::NothingToDo);
        assert!(!dir.join("retire.json.tmp").exists());
        fs::write(dir.join("retire.json.tmp"), b"partial").unwrap();
        assert!(matches!(retire(dir).unwrap(), Outcome::Retired { .. }));
        assert_eq!(pair(dir).unwrap().cert_der(), next.cert_der());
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
        fs::copy(dir.join("ca.key"), dir.join(format!("{fingerprint}.key.dying")))
            .unwrap();
        fs::copy(dir.join("ca.crt"), dir.join("retired").join(format!("{fingerprint}.crt")))
            .unwrap();
        assert!(matches!(recover(dir).unwrap(), Outcome::Retired { .. }));
        assert_eq!(pair(dir).unwrap().cert_der(), next.cert_der());
    }

    #[test]
    fn incomplete_staging_is_rebuilt_from_complete_authorities() {
        let mut failures = Vec::new();
        for state in 0..7 {
            let (temp, old, next) = setup();
            let dir = temp.path();
            STOP.with(|s| s.set(3));
            assert!(retire(dir).is_err());
            STOP.with(|s| s.set(0));
            let staged = dir.join("promoted");
            fs::create_dir(&staged).unwrap();
            if state == 1 || state >= 3 {
                fs::copy(dir.join("next/ca.key"), staged.join("ca.key")).unwrap();
            } else if state == 2 {
                fs::write(staged.join("ca.key"), b"partial key").unwrap();
            }
            if state >= 3 {
                fs::copy(dir.join("next/ca.crt"), staged.join("ca.crt")).unwrap();
            }
            match state {
                4 => fs::write(staged.join("old.crt"), b"").unwrap(),
                5 => fs::write(staged.join("old.crt"), b"partial certificate").unwrap(),
                6 => fs::copy(dir.join("next/ca.crt"), staged.join("old.crt"))
                    .map(|_| ()).unwrap(),
                _ => (),
            }
            match recover(dir) {
                Ok(Outcome::Retired { fingerprint: id }) => {
                    assert_eq!(id, fingerprint(&old), "state {state}");
                    assert_eq!(pair(dir).unwrap().cert_der(), next.cert_der(), "state {state}");
                    assert!(!dir.join("retire.json").exists(), "state {state}");
                }
                result => failures.push(format!("state {state}: {result:?}")),
            }
        }
        assert!(failures.is_empty(), "{}", failures.join(", "));
    }

    #[test]
    fn partial_intermediate_states_complete() {
        for state in 0..7 {
            let (temp, old, next) = setup();
            let dir = temp.path();
            let id = fingerprint(&old);
            let step = if state < 2 { 4 } else if state == 2 { 6 }
                else if state == 3 { 7 } else if state == 4 { 3 } else { 5 };
            STOP.with(|s| s.set(step));
            assert!(retire(dir).is_err());
            STOP.with(|s| s.set(0));
            match state {
                0 => fs::write(dir.join("retired").join(format!("{id}.crt.tmp")), b"partial")
                    .unwrap(),
                1 => {
                    fs::copy(dir.join("ca.crt"), dir.join("retired").join(format!("{id}.crt")))
                        .unwrap();
                }
                2 => overwrite(&dir.join(format!("{id}.key.dying"))).unwrap(),
                3 => fs::remove_file(dir.join("next/ca.key")).unwrap(),
                4 => {
                    fs::copy(dir.join("ca.key"),
                        dir.join(format!("{id}.key.dying"))).unwrap();
                    let mut file = fs::OpenOptions::new().write(true).open(dir.join("ca.key"))
                        .unwrap();
                    file.write_all(&[0; 32]).unwrap();
                    file.sync_all().unwrap();
                }
                5 => {
                    let bytes = fs::read(dir.join("next/ca.key")).unwrap();
                    fs::write(dir.join("ca.key"), &bytes[..64]).unwrap();
                }
                6 => {
                    let bytes = fs::read(dir.join("next/ca.crt")).unwrap();
                    fs::write(dir.join("ca.crt"), &bytes[..64]).unwrap();
                }
                _ => unreachable!(),
            }
            assert!(matches!(recover(dir).unwrap(), Outcome::Retired { .. }), "state {state}");
            assert_eq!(pair(dir).unwrap().cert_der(), next.cert_der());
            assert!(!dir.join("retire.json").exists());
            assert!(!dir.join(format!("{id}.key.dying")).exists());
        }
    }

    #[test]
    fn unknown_next_entries_are_preserved_across_interruption_and_collisions() {
        let (temp, old, next) = setup();
        let dir = temp.path();
        STOP.with(|s| s.set(7));
        assert!(retire(dir).is_err());
        STOP.with(|s| s.set(0));
        let dest = dir.join("retired").join(format!("next-{}", &fingerprint(&old)[..16]));
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("damaged"), b"already there").unwrap();
        fs::write(dir.join("next/damaged"), b"quarantined").unwrap();
        fs::create_dir(dir.join("next/folder")).unwrap();
        fs::write(dir.join("next/folder/child"), b"inside").unwrap();
        symlink("missing", dir.join("next/link")).unwrap();
        for _ in 0..3 {
            STOP.with(|s| s.set(9));
            assert!(recover(dir).is_err());
            STOP.with(|s| s.set(0));
        }
        assert!(matches!(recover(dir).unwrap(), Outcome::Retired { .. }));
        assert_eq!(pair(dir).unwrap().cert_der(), next.cert_der());
        assert_eq!(fs::read(dest.join("damaged")).unwrap(), b"already there");
        assert_eq!(fs::read(dest.join("damaged-1")).unwrap(), b"quarantined");
        assert_eq!(fs::read(dest.join("folder/child")).unwrap(), b"inside");
        assert_eq!(fs::read_link(dest.join("link")).unwrap(), Path::new("missing"));
        assert!(!dir.join("next").exists());
    }

    #[test]
    fn recovery_restages_after_only_the_key_was_promoted() {
        let (temp, _, next) = setup();
        let dir = temp.path();
        STOP.with(|stop| stop.set(5));
        assert!(retire(dir).is_err());
        STOP.with(|stop| stop.set(0));
        fs::rename(dir.join("promoted/ca.key"), dir.join("ca.key")).unwrap();
        assert!(matches!(recover(dir).unwrap(), Outcome::Retired { .. }));
        assert_eq!(pair(dir).unwrap().cert_der(), next.cert_der());
        assert!(!dir.join("promoted").exists());
    }

    #[test]
    fn foreign_next_pair_is_preserved_when_promoted_pair_is_complete() {
        let (temp, old, successor) = setup();
        let dir = temp.path();
        STOP.with(|stop| stop.set(5));
        assert!(retire(dir).is_err());
        STOP.with(|stop| stop.set(0));
        fs::remove_file(dir.join("next/ca.key")).unwrap();
        fs::remove_file(dir.join("next/ca.crt")).unwrap();
        let foreign = Ca::generate_next(1_800_000_100, &old).unwrap();
        foreign.save(&dir.join("next")).unwrap();
        assert!(matches!(recover(dir).unwrap(), Outcome::Retired { .. }));
        assert_eq!(pair(dir).unwrap().cert_der(), successor.cert_der());
        let archived = dir.join("retired").join(format!("next-{}", &fingerprint(&old)[..16]));
        assert_eq!(pair(&archived).unwrap().cert_der(), foreign.cert_der());
    }

    #[test]
    fn absent_successor_does_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let old = Ca::generate(1_800_000_000).unwrap();
        old.save(temp.path()).unwrap();
        let cert = fs::read(temp.path().join("ca.crt")).unwrap();
        let key = fs::read(temp.path().join("ca.key")).unwrap();
        assert_eq!(retire(temp.path()).unwrap(), Outcome::NothingToDo);
        assert_eq!(fs::read(temp.path().join("ca.crt")).unwrap(), cert);
        assert_eq!(fs::read(temp.path().join("ca.key")).unwrap(), key);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 2);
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
            let before = snapshot(dir);
            assert!(retire(dir).is_err(), "{name}");
            assert_eq!(snapshot(dir), before, "{name}");
        }
    }

    #[test]
    fn symlinked_ca_directory_is_refused_without_changes() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("actual");
        fs::create_dir(&real).unwrap();
        let old = Ca::generate(1_800_000_000).unwrap();
        old.save(&real).unwrap();
        Ca::generate_next(1_800_000_001, &old).unwrap().save_next(&real).unwrap();
        let link = temp.path().join("ca");
        symlink(&real, &link).unwrap();
        let before = snapshot(temp.path());
        assert!(retire(&link).is_err());
        assert!(snapshot(temp.path()) == before);
    }

    #[test]
    fn marker_and_retired_symlinks_are_refused() {
        for name in ["retire.json", "retire.json.tmp", "retired"] {
            let (temp, _, _) = setup();
            let dir = temp.path();
            symlink(dir.join("next"), dir.join(name)).unwrap();
            let before = snapshot(dir);
            assert!(retire(dir).is_err(), "{name}");
            assert_eq!(snapshot(dir), before, "{name}");
        }
    }

    #[test]
    fn recovery_refuses_symlinked_quarantine_destination_without_changes() {
        let (temp, old, _) = setup();
        let dir = temp.path();
        STOP.with(|s| s.set(7));
        assert!(retire(dir).is_err());
        STOP.with(|s| s.set(0));
        fs::write(dir.join("next/unknown"), b"content").unwrap();
        let name = format!("next-{}", &fingerprint(&old)[..16]);
        symlink(dir.join("next"), dir.join("retired").join(name)).unwrap();
        let before = snapshot(dir);
        assert!(recover(dir).is_err());
        assert!(snapshot(dir) == before);
    }

    #[test]
    fn recovery_refuses_symlinks_in_retired_files() {
        for suffix in ["crt", "crt.tmp", "key.dying"] {
            let (temp, old, _) = setup();
            let dir = temp.path();
            STOP.with(|s| s.set(3));
            assert!(retire(dir).is_err());
            STOP.with(|s| s.set(0));
            let parent = if suffix == "key.dying" { dir.to_path_buf() } else { dir.join("retired") };
            let path = parent.join(format!("{}.{suffix}", fingerprint(&old)));
            symlink(dir.join("next/ca.crt"), &path).unwrap();
            let before = snapshot(dir);
            assert!(recover(dir).is_err(), "{suffix}");
            assert_eq!(snapshot(dir), before, "{suffix}");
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
            assert_eq!(fs::metadata(dir.join("ca.key")).unwrap().permissions().mode() & 0o777,
                0o600);
            assert_eq!(fs::metadata(dir.join("retired")).unwrap().permissions().mode() & 0o777,
                0o700);
            assert_eq!(retire(dir).unwrap(), Outcome::NothingToDo);
        }
    }
}