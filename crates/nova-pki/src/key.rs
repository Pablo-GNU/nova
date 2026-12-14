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

    /// Write the PKCS#8 PEM to `path` with mode `0600` (Unix), also when the file exists.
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

/// Create or overwrite `path` with `bytes`, mode `0600` on Unix (set through the opened handle).
pub(crate) fn write_secret(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}
