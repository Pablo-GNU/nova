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

    pub fn sign_message(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
        use rcgen::SigningKey;
        Ok(self.kp.sign(message)?)
    }

    pub fn verify_message(&self, message: &[u8], signature: &[u8]) -> bool {
        aws_lc_rs::signature::UnparsedPublicKey::new(
            &aws_lc_rs::signature::ML_DSA_87, self.kp.public_key_raw(),
        ).verify(message, signature).is_ok()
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

/// A staged file: written, fsynced, not yet at its final name. Dropping it removes the temp
/// file unless it was published (renamed into place), so no early return leaves one behind.
pub(crate) struct Staged {
    tmp: std::path::PathBuf,
    mode: u32,
    published: bool,
}

#[cfg(test)]
thread_local! {
    /// Test switch: behave as if the filesystem has no hard links.
    pub(crate) static FORCE_NO_HARD_LINK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Test switch: `hard_link` fails with this error kind.
    pub(crate) static FORCE_LINK_ERROR: std::cell::Cell<Option<std::io::ErrorKind>> = const { std::cell::Cell::new(None) };
    static FAIL_AFTER_BACKUP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Errors that mean "this filesystem or user cannot make hard links" (no support, `EPERM` on
/// links, link across devices). Only these fall back to creating the final name; anything else
/// (no space, I/O error, missing directory, ...) is a real failure and propagates.
fn hard_link_unsupported(kind: std::io::ErrorKind) -> bool {
    use std::io::ErrorKind::*;
    matches!(kind, Unsupported | PermissionDenied | CrossesDevices)
}

fn create_new(path: &Path, mode: u32) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    opts.open(path)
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
    let mut f = create_new(&tmp, mode)?;
    // From here the guard owns the temp file, so a failed write removes it too.
    let staged = Staged {
        tmp,
        mode,
        published: false,
    };
    f.write_all(bytes).and_then(|()| f.sync_all())?;
    Ok(staged)
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.published {
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

impl Staged {
    /// Atomically replace `target` (a symlink at `target` is replaced, not followed).
    pub(crate) fn rename_over(mut self, target: &Path) -> Result<(), Error> {
        std::fs::rename(&self.tmp, target)?;
        self.published = true;
        Ok(())
    }

    /// Move to `target` only if nothing exists there: a hard link (atomic), or, when the
    /// filesystem cannot hard link, `create_new` on the final name + write + fsync (still never
    /// clobbers, but a crash can leave a partial file; the partial file is removed on failure).
    pub(crate) fn link_new(self, target: &Path) -> Result<(), Error> {
        #[cfg(test)]
        let forced = FORCE_NO_HARD_LINK.with(|f| f.get());
        #[cfg(not(test))]
        let forced = false;
        #[cfg(test)]
        let injected = FORCE_LINK_ERROR.with(|f| f.get());
        #[cfg(not(test))]
        let injected: Option<std::io::ErrorKind> = None;
        let linked = if let Some(k) = injected {
            Err(std::io::Error::from(k))
        } else if forced {
            Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
        } else {
            std::fs::hard_link(&self.tmp, target)
        };
        match linked {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(e.into()),
            Err(e) if hard_link_unsupported(e.kind()) => self.copy_new(target),
            Err(e) => Err(e.into()),
        }
    }

    fn copy_new(&self, target: &Path) -> Result<(), Error> {
        let bytes = std::fs::read(&self.tmp)?;
        let mut f = create_new(target, self.mode)?;
        if let Err(e) = f.write_all(&bytes).and_then(|()| f.sync_all()) {
            drop(f);
            let _ = std::fs::remove_file(target);
            return Err(e.into());
        }
        Ok(())
    }
}

/// Replace `path` atomically with `bytes`, mode `0600` on Unix from creation (temp file in the
/// same directory, fsync, rename). A symlink at `path` is replaced, never followed.
pub fn write_secret(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    stage(path, bytes, 0o600)?.rename_over(path)?;
    sync_dir(path);
    Ok(())
}

/// Atomically replace certificate contents with a synced, mode 0644 file.
pub fn write_certificate(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    stage(path, bytes, 0o644)?.rename_over(path)?;
    sync_dir(path);
    Ok(())
}

/// Atomically replace a certificate after publishing a non-overwriting, fsynced backup.
/// The caller must serialize writers and ensure the original is a regular file in a private directory.
pub fn replace_certificate_with_backup(path: &Path, backup: &Path, old: &[u8], new: &[u8]) -> Result<(), Error> {
    if path.parent() != backup.parent() || path == backup {
        return Err(Error::InvalidMaterial("certificate and backup must be distinct files in one directory".into()));
    }
    let staged_new = stage(path, new, 0o644)?;
    stage(backup, old, 0o644)?.link_new(backup)?;
    sync_dir(backup);
    staged_new.rename_over(path)?;
    sync_dir(path);
    Ok(())
}

/// Replace a certificate after atomically rotating its previous contents into the backup.
/// The caller must serialize writers and validate the original file and directory.
pub fn rotate_certificate_with_backup(
    path: &Path,
    backup: &Path,
    old: &[u8],
    new: &[u8],
) -> Result<(), Error> {
    if path.parent() != backup.parent() || path == backup {
        return Err(Error::InvalidMaterial("certificate and backup must be distinct files in one directory".into()));
    }
    let staged_new = stage(path, new, 0o644)?;
    let staged_backup = stage(backup, old, 0o644)?;
    staged_backup.rename_over(backup)?;
    sync_dir(backup);
    #[cfg(test)]
    if FAIL_AFTER_BACKUP.with(|flag| flag.get()) {
        return Err(std::io::Error::other("injected failure after backup rotation").into());
    }
    staged_new.rename_over(path)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn temps(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect()
    }

    #[test]
    fn rotation_failure_after_backup_keeps_old_certificate() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("server.crt");
        let backup = d.path().join("server.crt.bak");
        std::fs::write(&path, b"old").unwrap();
        std::fs::write(&backup, b"older").unwrap();
        FAIL_AFTER_BACKUP.with(|flag| flag.set(true));
        let result = rotate_certificate_with_backup(&path, &backup, b"old", b"new");
        FAIL_AFTER_BACKUP.with(|flag| flag.set(false));
        assert!(result.is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"old");
        assert_eq!(std::fs::read(backup).unwrap(), b"old");
        assert!(temps(d.path()).is_empty());
    }

    #[test]
    fn dropping_a_staged_file_removes_the_temp() {
        let d = tempfile::tempdir().unwrap();
        let s = stage(&d.path().join("x"), b"data", 0o600).unwrap();
        assert_eq!(temps(d.path()).len(), 1);
        drop(s);
        assert!(temps(d.path()).is_empty());
    }

    #[test]
    fn failed_link_leaves_no_temp_and_keeps_the_existing_file() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("x");
        std::fs::write(&target, b"old").unwrap();
        let s = stage(&target, b"new", 0o600).unwrap();
        let err = s.link_new(&target).unwrap_err();
        assert!(matches!(err, Error::Io(e) if e.kind() == std::io::ErrorKind::AlreadyExists));
        assert!(temps(d.path()).is_empty());
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
    }

    #[test]
    fn published_rename_keeps_the_target_and_leaves_no_temp() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("x");
        stage(&target, b"new", 0o600)
            .unwrap()
            .rename_over(&target)
            .unwrap();
        assert!(temps(d.path()).is_empty());
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
    }

    #[test]
    fn only_unsupported_link_errors_fall_back_to_a_copy() {
        use std::io::ErrorKind::*;
        for k in [Unsupported, PermissionDenied, CrossesDevices] {
            assert!(hard_link_unsupported(k), "{k:?}");
            FORCE_LINK_ERROR.with(|f| f.set(Some(k)));
            let d = tempfile::tempdir().unwrap();
            let target = d.path().join("x");
            let r = stage(&target, b"fresh", 0o600).unwrap().link_new(&target);
            FORCE_LINK_ERROR.with(|f| f.set(None));
            r.unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), b"fresh", "{k:?}");
        }
        for k in [
            Other,
            NotFound,
            StorageFull,
            TimedOut,
            Interrupted,
            ReadOnlyFilesystem,
        ] {
            assert!(!hard_link_unsupported(k), "{k:?}");
            FORCE_LINK_ERROR.with(|f| f.set(Some(k)));
            let d = tempfile::tempdir().unwrap();
            let target = d.path().join("x");
            let r = stage(&target, b"fresh", 0o600).unwrap().link_new(&target);
            FORCE_LINK_ERROR.with(|f| f.set(None));
            assert!(
                matches!(&r, Err(Error::Io(e)) if e.kind() == k),
                "{k:?}: {r:?}"
            );
            assert!(!target.exists(), "no fallback copy for {k:?}");
            assert!(temps(d.path()).is_empty(), "{k:?}");
        }
    }

    #[test]
    fn fallback_without_hard_links_creates_the_file_and_never_clobbers() {
        FORCE_NO_HARD_LINK.with(|f| f.set(true));
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("x");
        stage(&target, b"fresh", 0o600)
            .unwrap()
            .link_new(&target)
            .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"fresh");
        assert!(temps(d.path()).is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(&target).unwrap().permissions().mode();
            assert_eq!(m & 0o777, 0o600);
        }
        let err = stage(&target, b"other", 0o600)
            .unwrap()
            .link_new(&target)
            .unwrap_err();
        assert!(matches!(err, Error::Io(e) if e.kind() == std::io::ErrorKind::AlreadyExists));
        assert_eq!(std::fs::read(&target).unwrap(), b"fresh");
        assert!(temps(d.path()).is_empty());
        FORCE_NO_HARD_LINK.with(|f| f.set(false));
    }
}
