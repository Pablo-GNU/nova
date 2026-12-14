use crate::storage::Store;
use nova_pki::{Ca, PkiKey};
use std::{fs, path::Path};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("state already exists at {0}; initialization refuses to overwrite it")]
    AlreadyExists(String),
    #[error("state directory must be private (mode 0700): {0}")]
    InsecureDirectory(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Pki(#[from] nova_pki::Error),
    #[error(transparent)]
    Store(#[from] crate::storage::Error),
}

pub struct InitReport {
    pub ca_fingerprint: String,
    pub names: Vec<String>,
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
