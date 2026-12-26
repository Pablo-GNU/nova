//! Prepare a successor without changing the current certificate authority.
use std::{fs, path::Path};

use nova_pki::Ca;

use super::init::Error;

const PREPARE_BEFORE: i64 = 3 * 365 * 86_400;

fn decide(not_after: i64, now: i64, clock_ok: bool, has_next: bool) -> bool {
    clock_ok && !has_next && not_after.saturating_sub(now) <= PREPARE_BEFORE
}

pub(super) fn prepare(dir: &Path, now: i64, clock_ok: bool) -> Result<Option<(Ca, bool)>, Error> {
    if !clock_ok {
        return Ok(None);
    }
    let _lock = super::server_cert::lock(dir, false)?;
    let ca_dir = dir.join("ca");
    let current = Ca::load(&ca_dir)?;
    let (not_before, not_after) = nova_pki::cert_validity(current.cert_der())?;
    if !decide(not_after, now, now >= not_before && now < not_after, false) {
        return Ok(None);
    }
    let next_dir = ca_dir.join("next");
    match fs::symlink_metadata(&next_dir) {
        Ok(metadata) if !metadata.file_type().is_dir() => {
            return Err(nova_pki::Error::InvalidMaterial(
                "next CA is not a directory".into(),
            ).into());
        }
        Ok(_) => {
            let load_error = match Ca::load_next(&ca_dir) {
                Ok(next) => return Ok(Some((next, false))),
                Err(error) => error,
            };
            let key = next_dir.join("ca.key");
            let cert = next_dir.join("ca.crt");
            let exists = |path: &Path| -> Result<bool, std::io::Error> {
                match fs::symlink_metadata(path) {
                    Ok(metadata) if metadata.file_type().is_file() => Ok(true),
                    Ok(_) => Err(std::io::Error::other("invalid next CA file type")),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                    Err(error) => Err(error),
                }
            };
            let has_key = exists(&key)?;
            let has_cert = exists(&cert)?;
            let incomplete = matches!(
                &load_error,
                nova_pki::Error::IncompleteCa(_) | nova_pki::Error::InvalidMaterial(_)
            ) || matches!(
                &load_error,
                nova_pki::Error::Io(error)
                    if matches!(error.kind(), std::io::ErrorKind::NotFound
                        | std::io::ErrorKind::InvalidData)
            );
            if !incomplete {
                return Err(load_error.into());
            }
            if has_key {
                fs::remove_file(key)?;
            }
            if has_cert {
                fs::remove_file(cert)?;
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    let next = Ca::generate_next(now, &current)?;
    next.save_next(&ca_dir)?;
    Ok(Some((next, true)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_and_incomplete_preparations() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = 1_800_000_000;
        super::super::init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let ca_dir = dir.join("ca");
        let current = Ca::load(&ca_dir).unwrap();
        let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
        let at = expiry - PREPARE_BEFORE;
        fs::create_dir(ca_dir.join("next")).unwrap();
        fs::write(ca_dir.join("next/ca.key"), b"incomplete").unwrap();
        assert!(Ca::load_next(&ca_dir).is_err());
        let results = std::thread::scope(|scope| {
            let first = scope.spawn(|| prepare(&dir, at, true));
            let second = scope.spawn(|| prepare(&dir, at, true));
            [first.join().unwrap(), second.join().unwrap()]
        });
        assert_eq!(results.iter().filter(|result| {
            matches!(result, Ok(Some((_, true))))
        }).count(), 1);
        let next = Ca::load_next(&ca_dir).unwrap();
        for result in results {
            match result {
                Ok(Some((loaded, _))) => assert_eq!(loaded.cert_der(), next.cert_der()),
                Err(Error::RenewalBusy) => (),
                _ => panic!("unexpected preparation result"),
            }
        }
        assert_eq!(Ca::load(&ca_dir).unwrap().cert_der(), current.cert_der());
        assert!(!prepare(&dir, at, true).unwrap().unwrap().1);
    }

    #[test]
    fn wrong_clock_does_not_create() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        super::super::init::init(&dir, &["127.0.0.1".into()], 1_800_000_000).unwrap();
        assert!(prepare(&dir, i64::MAX, false).unwrap().is_none());
        assert!(!dir.join("ca/next").exists());
    }

    #[test]
    fn threshold_and_guards() {
        let expiry = 2_000_000_000;
        assert!(!decide(expiry, expiry - PREPARE_BEFORE - 86_400, true, false));
        assert!(decide(expiry, expiry - PREPARE_BEFORE, true, false));
        assert!(!decide(expiry, expiry - PREPARE_BEFORE, false, false));
        assert!(!decide(expiry, expiry - PREPARE_BEFORE, true, true));
    }
}
