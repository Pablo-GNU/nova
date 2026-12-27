//! Server certificate renewal primitives. The caller decides when to reload TLS.
use std::{fs, io::Read, path::Path, sync::Arc};

use nova_pki::{Ca, PkiKey};
use tokio_rustls::rustls::ServerConfig;

use super::init::{server_cert_due, Error};

#[derive(Debug, Clone)]
pub struct Loaded {
    pub der: Vec<u8>,
    pub not_after: i64,
}

#[derive(Debug)]
pub enum Outcome {
    NotDue,
    ClockNotCredible,
    Renewed(Loaded),
    ChangedOnDisk(Loaded),
}

pub(crate) fn lock(state_dir: &Path, wait: bool) -> Result<fs::File, Error> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let file = options.open(state_dir.join("server/renew.lock"))?;
    if wait { file.lock()?; } else {
        file.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => Error::RenewalBusy,
            std::fs::TryLockError::Error(error) => Error::Io(error),
        })?;
    }
    Ok(file)
}

pub fn load(state_dir: &Path) -> Result<Loaded, Error> {
    load_path(&state_dir.join("server/server.crt"))
}

fn load_path(path: &Path) -> Result<Loaded, Error> {
    let invalid = || {
        nova_pki::Error::InvalidMaterial("server certificate is not a regular file".into())
    };
    if !fs::metadata(&path)?.is_file() {
        return Err(invalid().into());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    let file = options.open(&path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid().into());
    }
    let mut pem = Vec::new();
    file.take(65_537).read_to_end(&mut pem)?;
    if pem.len() > 65_536 {
        return Err(nova_pki::Error::InvalidMaterial(
            "server certificate exceeds 64 KiB".into(),
        ).into());
    }
    let der = pem::parse(pem)
        .map_err(|e| nova_pki::Error::InvalidMaterial(format!("server certificate PEM: {e}")))?
        .into_contents();
    let (_, not_after) = nova_pki::cert_validity(&der)?;
    Ok(Loaded { der, not_after })
}

/// Read a successor, distinguishing absence from invalid or inaccessible material.
pub(crate) fn load_optional_next(dir: &Path) -> Result<Option<Ca>, Error> {
    let next_dir = dir.join("next");
    match fs::symlink_metadata(&next_dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(_) => (),
    }
    let absent = |path: &Path| matches!(
        fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound
    );
    if absent(&next_dir.join("ca.crt")) && absent(&next_dir.join("ca.key")) {
        return Ok(None);
    }
    Ok(Some(Ca::load_next(dir)?))
}

/// Derive the client trust anchors from the current and valid successor authorities.
pub(crate) fn client_roots(
    state_dir: &Path, loaded: &Loaded, now: i64,
) -> Result<Vec<Vec<u8>>, Error> {
    let dir = state_dir.join("ca");
    let current = Ca::load(&dir)?;
    let mut roots = vec![current.cert_der().to_vec()];
    let Some(next) = load_optional_next(&dir)? else { return Ok(roots) };
    let (start, end) = nova_pki::cert_validity(next.cert_der())?;
    if now < start || now > end {
        return Ok(roots);
    }
    let endorsed = current.sign_offer(next.cert_der())
        .and_then(|offer| nova_pki::verify_offer(current.cert_der(), &offer, now)).is_ok();
    let key = PkiKey::load(&state_dir.join("server/server.key"))?;
    let switched = next.server_names_verified(&loaded.der, &key, now, true).is_ok();
    if endorsed || switched {
        roots.push(next.cert_der().to_vec());
    }
    Ok(roots)
}

pub(crate) fn tls_config_with_roots(
    state_dir: &Path, loaded: &Loaded, roots: &[Vec<u8>],
) -> Result<Arc<ServerConfig>, Error> {
    tls_config_with_clock(state_dir, loaded, roots, None)
}

pub(crate) fn tls_config_with_clock(
    state_dir: &Path, loaded: &Loaded, roots: &[Vec<u8>],
    clock: Option<Arc<dyn tokio_rustls::rustls::time_provider::TimeProvider>>,
) -> Result<Arc<ServerConfig>, Error> {
    let key = PkiKey::load(&state_dir.join("server/server.key"))?;
    let roots: Vec<&[u8]> = roots.iter().map(Vec::as_slice).collect();
    Ok(Arc::new(nova_pki::server_config_with(
        &roots, vec![loaded.der.clone().into()], &key, clock,
    )?))
}

pub fn tls_config(state_dir: &Path, loaded: &Loaded) -> Result<Arc<ServerConfig>, Error> {
    let roots = client_roots(state_dir, loaded, chrono::Utc::now().timestamp())?;
    tls_config_with_roots(state_dir, loaded, &roots)
}

/// Switch the server leaf to the prepared successor under the renewal lock.
pub fn switch_server_cert(state_dir: &Path, now: i64) -> Result<Outcome, Error> {
    validate_switch_directory(state_dir)?;
    let guard = lock(state_dir, false)?;
    switch_server_cert_locked(state_dir, now, &guard)
}

fn validate_switch_directory(state_dir: &Path) -> Result<(), Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(state_dir)?.permissions().mode() & 0o077 != 0 {
            return Err(Error::InsecureDirectory(state_dir.display().to_string()));
        }
    }
    let server = state_dir.join("server");
    if !fs::symlink_metadata(&server)?.file_type().is_dir() {
        return Err(nova_pki::Error::InvalidMaterial(
            "server directory must not be a symlink".into(),
        ).into());
    }
    Ok(())
}

pub(super) fn switch_server_cert_locked(
    state_dir: &Path, now: i64, _guard: &fs::File,
) -> Result<Outcome, Error> {
    validate_switch_directory(state_dir)?;
    let server = state_dir.join("server");
    let current = load(state_dir)?;
    let (not_before, _) = nova_pki::cert_validity(&current.der)?;
    if now < not_before {
        return Ok(Outcome::ClockNotCredible);
    }
    let key = PkiKey::load(&server.join("server.key"))?;
    let old_ca = Ca::load(&state_dir.join("ca"))?;
    let next = Ca::load_next(&state_dir.join("ca"))?;
    if next.server_names_verified(&current.der, &key, now, false).is_ok() {
        return Ok(Outcome::NotDue);
    }
    let names = old_ca.server_names_verified(&current.der, &key, now, true)?;
    let issued = next.issue_server(&names, &key, now)?;
    if next.server_names_verified(&issued.der, &key, now, false)? != names {
        return Err(nova_pki::Error::InvalidMaterial("server names changed".into()).into());
    }
    let switched = Loaded { der: issued.der, not_after: issued.not_after };
    tls_config(state_dir, &switched)?;
    let path = server.join("server.crt");
    if !fs::symlink_metadata(&path)?.file_type().is_file() {
        return Err(nova_pki::Error::InvalidMaterial(
            "server certificate must not be a symlink".into(),
        ).into());
    }
    let old = fs::read(&path)?;
    let new = pem::encode(&pem::Pem::new("CERTIFICATE", switched.der.clone()));
    nova_pki::rotate_certificate_with_backup(
        &path, &server.join("server.crt.auto.bak"), &old, new.as_bytes(),
    )?;
    Ok(Outcome::Renewed(switched))
}

pub fn renew_if_due(state_dir: &Path, loaded: &Loaded, now: i64) -> Result<Outcome, Error> {
    renew_if_due_with(state_dir, loaded, now, |_| Ok(()))
}

pub(super) fn issuer(
    dir: &Path, der: &[u8], key: &PkiKey, now: i64, allow_expired: bool,
) -> Result<Ca, Error> {
    let current = Ca::load(dir)?;
    match current.server_names_verified(der, key, now, allow_expired) {
        Ok(_) => Ok(current),
        Err(original) => {
            if let Ok(next) = Ca::load_next(dir) {
                if next.server_names_verified(der, key, now, allow_expired).is_ok() {
                    return Ok(next);
                }
            }
            Err(original.into())
        }
    }
}

/// Lock the certificate and identify its issuer only when disk and the listener agree.
pub(crate) fn issuing_ca(
    state_dir: &Path, presented: &[u8], now: i64,
) -> Result<(fs::File, Ca), Error> {
    let guard = lock(state_dir, false)?;
    let loaded = load(state_dir)?;
    if loaded.der != presented {
        return Err(Error::ReloadPending);
    }
    let key = PkiKey::load(&state_dir.join("server/server.key"))?;
    let ca = issuer(&state_dir.join("ca"), &loaded.der, &key, now, false)?;
    Ok((guard, ca))
}

/// Reissue under the lock and restore the old leaf if post-write validation fails.
#[doc(hidden)]
pub fn renew_if_due_with<F>(
    state_dir: &Path,
    loaded: &Loaded,
    now: i64,
    build: F,
) -> Result<Outcome, Error>
where
    F: FnOnce(&Loaded) -> Result<(), Error>,
{
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(state_dir)?.permissions().mode() & 0o077 != 0 {
            return Err(Error::InsecureDirectory(state_dir.display().to_string()));
        }
    }
    let server = state_dir.join("server");
    if !fs::symlink_metadata(&server)?.file_type().is_dir() {
        return Err(nova_pki::Error::InvalidMaterial(
            "server directory must not be a symlink".into(),
        ).into());
    }
    let mut held = None;
    loop {
        let current = load(state_dir)?;
        let (not_before, _) = nova_pki::cert_validity(&current.der)?;
        if now < not_before {
            return Ok(Outcome::ClockNotCredible);
        }
        if current.der != loaded.der {
            let key = PkiKey::load(&server.join("server.key"))?;
            issuer(&state_dir.join("ca"), &current.der, &key, now, false)?;
            tls_config(state_dir, &current)?;
            return Ok(Outcome::ChangedOnDisk(current));
        }
        if !server_cert_due(&current.der, now) {
            return Ok(Outcome::NotDue);
        }
        if !fs::symlink_metadata(server.join("server.crt"))?.file_type().is_file() {
            return Err(nova_pki::Error::InvalidMaterial(
                "server certificate must not be a symlink".into(),
            ).into());
        }
        if held.is_none() {
            held = Some(lock(state_dir, false)?);
            continue;
        }
        let key = PkiKey::load(&server.join("server.key"))?;
        let ca = issuer(&state_dir.join("ca"), &current.der, &key, now, true)?;
        let names = ca.server_names_verified(&current.der, &key, now, true)?;
        let issued = ca.renew_server(&current.der, &key, now)?;
        let new_names = ca.server_names_verified(&issued.der, &key, now, false)?;
        if names != new_names || issued.not_after <= current.not_after {
            return Err(nova_pki::Error::InvalidMaterial(
                "renewed certificate names or expiry invalid".into(),
            ).into());
        }
        let renewed = Loaded {
            der: issued.der,
            not_after: issued.not_after,
        };
        tls_config(state_dir, &renewed)?;
        let path = server.join("server.crt");
        let old = fs::read(&path)?;
        let new = pem::encode(&pem::Pem::new("CERTIFICATE", renewed.der.clone()));
        nova_pki::rotate_certificate_with_backup(
            &path,
            &server.join("server.crt.auto.bak"),
            &old,
            new.as_bytes(),
        )?;
        if let Err(error) = build(&renewed) {
            if let Err(restore) = nova_pki::write_certificate(&path, &old) {
                return Err(nova_pki::Error::InvalidMaterial(format!(
                    "TLS build failed: {error}; certificate restoration failed: {restore}"
                )).into());
            }
            return Err(error);
        }
        return Ok(Outcome::Renewed(renewed));
    }
}
