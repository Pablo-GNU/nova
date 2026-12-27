use crate::storage::Store;
use nova_pki::{Ca, PkiKey};
use std::{fs, path::Path};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("state already exists at {0}; initialization refuses to overwrite it")]
    AlreadyExists(String),
    #[error("state directory must be private (mode 0700): {0}")]
    InsecureDirectory(String),
    #[error("server certificate renewal is busy; retry later")]
    RenewalBusy,
    #[error("server certificate reload pending; retry")]
    ReloadPending,
    #[error("start nova-core once to finish the CA retirement")]
    RetirementPending,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Pki(#[from] nova_pki::Error),
    #[error(transparent)]
    Store(#[from] crate::storage::Error),
}

/// Return whether the server certificate has at most 30 days remaining.
/// Invalid certificates and clocks earlier than not-before are not eligible for renewal.
pub fn server_cert_due(der: &[u8], now: i64) -> bool {
    match nova_pki::cert_validity(der) {
        Ok((not_before, not_after)) => {
            now >= not_before && not_after.saturating_sub(now) <= 30 * 86_400
        }
        Err(_) => false,
    }
}

pub struct InitReport {
    pub ca_fingerprint: String,
    pub names: Vec<String>,
}

/// Reissue the server leaf without changing the existing CA or key. Stop the daemon and
/// serialize invocations before calling this function; an existing backup is never overwritten.
pub fn reissue_server(state_dir: &Path, names: &[String], now: i64) -> Result<InitReport, Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(state_dir)?.permissions().mode() & 0o077 != 0 {
            return Err(Error::InsecureDirectory(state_dir.display().to_string()));
        }
    }
    let server = state_dir.join("server");
    let leaf = server.join("server.crt");
    if !fs::symlink_metadata(&server)?.file_type().is_dir()
        || !fs::symlink_metadata(&leaf)?.file_type().is_file()
    {
        return Err(nova_pki::Error::InvalidMaterial("server directory and certificate must not be symlinks".into()).into());
    }
    let _lock = super::server_cert::lock(state_dir, true)?;
    match fs::symlink_metadata(state_dir.join("ca/retire.json")) {
        Ok(_) => return Err(Error::RetirementPending),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    let old_pem = fs::read(&leaf)?;
    let old_der = pem::parse(&old_pem).map_err(|e| nova_pki::Error::InvalidMaterial(format!("server certificate PEM: {e}")))?.into_contents();
    let ca = Ca::load(&state_dir.join("ca"))?;
    let key = PkiKey::load(&server.join("server.key"))?;
    let (issued, all_names) = ca.reissue_server(&old_der, names, &key, now)?;
    let new_pem = pem::encode(&pem::Pem::new("CERTIFICATE", issued.der));
    nova_pki::replace_certificate_with_backup(&leaf, &server.join("server.crt.bak"), &old_pem, new_pem.as_bytes())?;
    Ok(InitReport { ca_fingerprint: nova_pki::sha384_hex(ca.cert_der()), names: all_names })
}

/// Initialize a new core identity and store. Time is UTC Unix seconds.
pub fn init(state_dir: &Path, names: &[String], now: i64) -> Result<InitReport, Error> {
    // Refuse existing artifacts before creating or changing any of them.
    for path in [
        state_dir.join("ca"),
        state_dir.join("server"),
        state_dir.join("core.db"),
    ] {
        match fs::symlink_metadata(&path) {
            Ok(_) => return Err(Error::AlreadyExists(path.display().to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    // Generate and validate all cryptographic material before writing state.
    let ca = Ca::generate(now)?;
    let key = PkiKey::generate()?;
    let cert = ca.issue_server(names, &key, now)?;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(state_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::symlink_metadata(state_dir)?.permissions().mode() & 0o777 != 0o700 {
            return Err(Error::InsecureDirectory(state_dir.display().to_string()));
        }
    }
    fs::create_dir(state_dir.join("ca"))?;
    fs::create_dir(state_dir.join("server"))?;
    ca.save(&state_dir.join("ca"))?;
    key.save(&state_dir.join("server/server.key"))?;
    fs::write(
        state_dir.join("server/server.crt"),
        pem::encode(&pem::Pem::new("CERTIFICATE", cert.der)),
    )?;
    Store::open(state_dir.join("core.db"))?;
    Ok(InitReport {
        ca_fingerprint: nova_pki::sha384_hex(ca.cert_der()),
        names: names.to_vec(),
    })
}
