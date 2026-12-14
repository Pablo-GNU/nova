use std::io::Write;
use std::path::Path;

use aws_lc_rs::digest;
use rcgen::{CertificateParams, DnType, KeyPair, PublicKeyData, PKCS_ML_DSA_87};
use rustls_pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

use crate::Error;

/// Lowercase hex SHA-384 of `data` (the certificate/key fingerprint everywhere in nova-pki).
pub fn sha384_hex(data: &[u8]) -> String {
    let d = digest::digest(&digest::SHA384, data);
    d.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// An ML-DSA-87 key pair (client, control or core server key). Persisted as PKCS#8 PEM.
pub struct PkiKey {
    pub(crate) kp: KeyPair,
}

impl std::fmt::Debug for PkiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PkiKey(ML-DSA-87, [elided])")
    }
}

impl PkiKey {
    pub fn generate() -> Result<Self, Error> {
        Ok(Self {
            kp: KeyPair::generate_for(&PKCS_ML_DSA_87)?,
        })
    }

    pub fn from_pem(pem: &str) -> Result<Self, Error> {
        let kp = KeyPair::from_pem_and_sign_algo(pem, &PKCS_ML_DSA_87)
            .map_err(|e| Error::InvalidMaterial(format!("not an ML-DSA-87 PKCS#8 key: {e}")))?;
        Ok(Self { kp })
    }

    /// PKCS#8 PEM of the private key. Treat as a secret.
    pub fn to_pem(&self) -> String {
        self.kp.serialize_pem()
    }

    /// Write the PKCS#8 PEM to `path` atomically with mode `0600` (Unix), replacing an existing
    /// file (or symlink) at `path`.
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        write_secret(path, self.to_pem().as_bytes())
    }

    pub fn load(path: &Path) -> Result<Self, Error> {
        Self::from_pem(&std::fs::read_to_string(path)?)
    }

    /// PKCS#8 DER for rustls.
    pub fn private_key_der(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.kp.serialize_der()))
    }

    /// DER SubjectPublicKeyInfo.
    pub fn spki_der(&self) -> Vec<u8> {
        self.kp.subject_public_key_info()
    }

    /// SHA-384 (hex) of the SubjectPublicKeyInfo: the key fingerprint of design §4.2 (SHA-384
    /// instead of SHA-256 under CNSA 2.0).
    pub fn spki_fingerprint(&self) -> String {
        sha384_hex(&self.spki_der())
    }

    /// A PKCS#10 CSR (ML-DSA-87) proving possession of this key. The CA takes only the public
    /// key from it; subject and requested extensions are ignored (design §4.2 step 5).
    pub fn csr_der(&self) -> Result<Vec<u8>, Error> {
        let mut p = CertificateParams::default();
        p.distinguished_name = rcgen::DistinguishedName::new();
        p.distinguished_name.push(DnType::CommonName, "nova");
        Ok(p.serialize_request(&self.kp)?.der().to_vec())
    }
}

/// A staged file: written, fsynced, not yet at its final name.
pub(crate) struct Staged {
    tmp: std::path::PathBuf,
}

/// Write `bytes` to a fresh temp file in the directory of `target` (`create_new`, so a
/// pre-planted file or symlink is never followed), mode `mode` on Unix from creation, fsynced.
pub(crate) fn stage(target: &Path, bytes: &[u8], mode: u32) -> Result<Staged, Error> {
    let dir = target.parent().filter(|d| !d.as_os_str().is_empty());
    let name = target
        .file_name()
        .ok_or_else(|| Error::InvalidMaterial("path has no file name".into()))?
        .to_string_lossy();
    let mut rnd = [0u8; 8];
    aws_lc_rs::rand::fill(&mut rnd).map_err(|_| Error::Rcgen("random failure".into()))?;
    let suffix: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
    let tmp_name = format!(".{name}.{suffix}.tmp");
    let tmp = match dir {
        Some(d) => d.join(tmp_name),
        None => tmp_name.into(),
    };
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut f = opts.open(&tmp)?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(Staged { tmp })
}

impl Staged {
    /// Atomically replace `target` (a symlink at `target` is replaced, not followed).
    pub(crate) fn rename_over(self, target: &Path) -> Result<(), Error> {
        std::fs::rename(&self.tmp, target).map_err(|e| {
            let _ = std::fs::remove_file(&self.tmp);
            Error::Io(e)
        })
    }

    /// Atomically move to `target` only if nothing exists there (hard link, then drop the temp).
    pub(crate) fn link_new(self, target: &Path) -> Result<(), Error> {
        let r = std::fs::hard_link(&self.tmp, target);
        let _ = std::fs::remove_file(&self.tmp);
        Ok(r?)
    }

    pub(crate) fn discard(self) {
        let _ = std::fs::remove_file(&self.tmp);
    }
}

/// Replace `path` atomically with `bytes`, mode `0600` on Unix from creation (temp file in the
/// same directory, fsync, rename). A symlink at `path` is replaced, never followed.
pub(crate) fn write_secret(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    stage(path, bytes, 0o600)?.rename_over(path)?;
    sync_dir(path);
    Ok(())
}

/// Best effort fsync of the directory holding `path`, so the rename is durable.
pub(crate) fn sync_dir(path: &Path) {
    let d = path.parent().filter(|d| !d.as_os_str().is_empty());
    if let Ok(f) = std::fs::File::open(d.unwrap_or(Path::new("."))) {
        let _ = f.sync_all();
    }
}
