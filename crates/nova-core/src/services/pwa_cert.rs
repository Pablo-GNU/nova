//! The certificate chain and its private key are one atomically replaced file. A crash
//! cannot expose a certificate from one generation with a key from another.

use std::{fs, io::Read, path::PathBuf, sync::Arc};
use tokio_rustls::rustls::{self, pki_types::{CertificateDer, PrivateKeyDer}};
use x509_parser::extensions::GeneralName;

pub type Error = Box<dyn std::error::Error + Send + Sync>;

pub(crate) enum ReplaceError { Invalid(Error), Storage(Error) }

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Revision {
    modified: Option<std::time::SystemTime>,
    size: u64,
    inode: u64,
}

pub struct Store {
    dir: PathBuf,
    name: String,
}

pub struct Loaded {
    pub not_after: i64,
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
}

impl std::fmt::Debug for Loaded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Loaded").field("not_after", &self.not_after).finish_non_exhaustive()
    }
}

impl Loaded {
    pub fn server_config(&self) -> Result<rustls::ServerConfig, Error> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?.with_no_client_auth()
            .with_single_cert(self.chain.clone(), self.key.clone_key())?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(config)
    }
}

pub(crate) fn valid_name(name: &str) -> bool {
    name.len() <= 253 && name.ends_with(".ts.net") && name.split('.').all(|label| {
        !label.is_empty() && label.len() <= 63 && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    })
}

impl Store {
    pub fn new(dir: PathBuf, name: &str) -> Result<Self, Error> {
        if !valid_name(name) { return Err("invalid Tailscale DNS name".into()); }
        match fs::create_dir(&dir) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        if !fs::symlink_metadata(&dir)?.file_type().is_dir() {
            return Err("certificate directory must not be a symlink".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self { dir, name: name.to_owned() })
    }

    pub(crate) fn revision(&self) -> std::io::Result<Revision> {
        let metadata = fs::symlink_metadata(self.dir.join("pwa.pem"))?;
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::MetadataExt;
            metadata.ino()
        };
        #[cfg(not(unix))]
        let inode = 0;
        Ok(Revision { modified: metadata.modified().ok(), size: metadata.len(), inode })
    }

    pub fn load(&self, now: i64) -> Result<Loaded, Error> {
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK)
                .bits() as i32);
        }
        let file = options.open(self.dir.join("pwa.pem"))?;
        let metadata = file.metadata()?;
        if !metadata.is_file() { return Err("certificate is not a regular file".into()); }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o7777 != 0o600 {
                return Err("certificate file must have mode 0600".into());
            }
        }
        let mut bytes = Vec::new();
        file.take(65_537).read_to_end(&mut bytes)?;
        if bytes.len() > 65_536 { return Err("certificate material is too large".into()); }
        check(&bytes, &self.name, now)
    }

    pub fn replace(&self, pem: &[u8], now: i64) -> Result<Loaded, Error> {
        self.replace_classified(pem, now).map_err(|error| match error {
            ReplaceError::Invalid(error) | ReplaceError::Storage(error) => error,
        })
    }

    pub(crate) fn replace_classified(&self, pem: &[u8], now: i64)
        -> Result<Loaded, ReplaceError> {
        if pem.len() > 65_536 {
            return Err(ReplaceError::Invalid("certificate material is too large".into()));
        }
        let loaded = check(pem, &self.name, now).map_err(ReplaceError::Invalid)?;
        nova_pki::write_secret(&self.dir.join("pwa.pem"), pem)
            .map_err(|error| ReplaceError::Storage(error.into()))?;
        fs::File::open(&self.dir).and_then(|dir| dir.sync_all())
            .map_err(|error| ReplaceError::Storage(error.into()))?;
        Ok(loaded)
    }

    pub fn due(loaded: Option<&Loaded>, now: i64) -> bool {
        loaded.is_none_or(|loaded| loaded.not_after.saturating_sub(now) <= 30 * 86_400)
    }
}

fn check(bytes: &[u8], name: &str, now: i64) -> Result<Loaded, Error> {
    let blocks = pem::parse_many(bytes)?;
    let mut chain = Vec::new();
    let mut key = None;
    for block in blocks {
        match block.tag() {
            "CERTIFICATE" if key.is_none() => {
                chain.push(CertificateDer::from(block.into_contents()));
            }
            "PRIVATE KEY" | "RSA PRIVATE KEY" | "EC PRIVATE KEY" if key.is_none() => {
                key = Some(PrivateKeyDer::try_from(block.into_contents())
                    .map_err(|_| "invalid private key")?);
            }
            _ => return Err("invalid certificate PEM sequence".into()),
        }
    }
    let leaf = chain.first().ok_or("missing certificate")?;
    let (rest, cert) = x509_parser::parse_x509_certificate(leaf)
        .map_err(|_| "invalid certificate")?;
    if !rest.is_empty() { return Err("invalid certificate".into()); }
    let san = cert.subject_alternative_name()?.ok_or("certificate has no SAN")?;
    if !san.value.general_names.iter().any(|entry| {
        matches!(entry, GeneralName::DNSName(dns) if dns.eq_ignore_ascii_case(name))
    }) { return Err("certificate name does not match".into()); }
    let start = cert.validity().not_before.timestamp();
    let end = cert.validity().not_after.timestamp();
    if now < start { return Err("certificate not valid yet".into()); }
    if now > end { return Err("certificate expired".into()); }
    let loaded = Loaded { not_after: end, chain, key: key.ok_or("missing private key")? };
    loaded.server_config()?;
    Ok(loaded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::{Read, Write}, sync::Arc, time::{SystemTime, UNIX_EPOCH}};
    use rcgen::{CertificateParams, KeyPair};

    const NAME: &str = "nova.example.ts.net";
    const DAY: i64 = 86_400;

    fn now() -> i64 {
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
    }

    fn material(name: &str, start: i64, end: i64) -> (Vec<u8>, Vec<u8>) {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(vec![name.to_owned()]).unwrap();
        params.not_before = time::OffsetDateTime::from_unix_timestamp(start).unwrap();
        params.not_after = time::OffsetDateTime::from_unix_timestamp(end).unwrap();
        let cert = params.self_signed(&key).unwrap();
        (format!("{}{}", cert.pem(), key.serialize_pem()).into_bytes(), cert.der().to_vec())
    }

    fn store() -> (tempfile::TempDir, Store) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path().join("cert"), NAME).unwrap();
        (temp, store)
    }

    #[test]
    fn name_validation() {
        let temp = tempfile::tempdir().unwrap();
        for (index, invalid) in ["ts.net", ".ts.net", "a..ts.net", "-a.ts.net", "a-.ts.net",
            "a.ts.net.", "a.ts.net/x", "*.ts.net", "a_ts.net", "a.ts.net:443", ""]
            .iter().enumerate() {
            assert!(Store::new(temp.path().join(index.to_string()), invalid).is_err(), "{invalid}");
        }
        assert!(Store::new(temp.path().join("valid"), NAME).is_ok());
    }

    #[test]
    fn validates_and_replaces() {
        let (temp, store) = store();
        let now = now();
        let (good, _) = material(NAME, now - DAY, now + 90 * DAY);
        let (other, _) = material("other.example.ts.net", now - DAY, now + DAY);
        let (expired, _) = material(NAME, now - 2 * DAY, now - DAY);
        let (future, _) = material(NAME, now + DAY, now + 2 * DAY);
        let entries = pem::parse_many(&good).unwrap();
        let other_entries = pem::parse_many(&other).unwrap();
        let wrong_key = format!("{}{}", pem::encode(&entries[0]), pem::encode(&other_entries[1]));
        let missing_key = pem::encode(&entries[0]);
        store.replace(&good, now).unwrap();
        let path = temp.path().join("cert/pwa.pem");
        for bad in [&other[..], &expired, &future, wrong_key.as_bytes(), missing_key.as_bytes()] {
            assert!(store.replace(bad, now).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), good);
            std::fs::write(&path, bad).unwrap();
            assert!(store.load(now).is_err());
            std::fs::write(&path, &good).unwrap();
        }
        let (next, _) = material(NAME, now - DAY, now + 60 * DAY);
        store.replace(&next, now).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), next);
        assert_eq!(store.load(now).unwrap().not_after, now + 60 * DAY);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_unsafe_files_and_directory() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let (temp, store) = store();
        let now = now();
        let (good, _) = material(NAME, now - DAY, now + DAY);
        store.replace(&good, now).unwrap();
        let path = temp.path().join("cert/pwa.pem");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(store.load(now).is_err());
        std::fs::rename(&path, temp.path().join("saved")).unwrap();
        symlink(temp.path().join("saved"), &path).unwrap();
        assert!(store.load(now).is_err());
        symlink(temp.path().join("cert"), temp.path().join("link")).unwrap();
        assert!(Store::new(temp.path().join("link"), NAME).is_err());
    }

    #[test]
    fn due_boundary_and_debug_redaction() {
        let (_temp, store) = store();
        let now = now();
        let (good, _) = material(NAME, now - DAY, now + 31 * DAY);
        let loaded = store.replace(&good, now).unwrap();
        assert!(Store::due(None, now));
        assert!(!Store::due(Some(&loaded), now));
        assert!(Store::due(Some(&loaded), now + DAY));
        assert!(Store::due(Some(&loaded), now + 31 * DAY));
        let key = pem::parse_many(&good).unwrap().pop().unwrap();
        assert!(!format!("{loaded:?}").contains(&pem::encode(&key)));
        assert!(!format!("{loaded:?}").contains(&format!("{:?}", key.contents())));
    }

    #[test]
    fn real_tls_handshake() {
        let (_temp, store) = store();
        let now = now();
        let (good, root) = material(NAME, now - DAY, now + DAY);
        let loaded = store.replace(&good, now).unwrap();
        let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
        let mut roots = tokio_rustls::rustls::RootCertStore::empty();
        roots.add(root.into()).unwrap();
        let client_config = tokio_rustls::rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions().unwrap().with_root_certificates(roots)
            .with_no_client_auth();
        let mut client = tokio_rustls::rustls::ClientConnection::new(
            Arc::new(client_config), NAME.try_into().unwrap()).unwrap();
        let mut server = tokio_rustls::rustls::ServerConnection::new(
            Arc::new(loaded.server_config().unwrap())).unwrap();
        for _ in 0..20 {
            let mut wire = Vec::new();
            client.write_tls(&mut wire).unwrap();
            server.read_tls(&mut &wire[..]).unwrap();
            server.process_new_packets().unwrap();
            wire.clear();
            server.write_tls(&mut wire).unwrap();
            client.read_tls(&mut &wire[..]).unwrap();
            client.process_new_packets().unwrap();
            if !client.is_handshaking() && !server.is_handshaking() { break; }
        }
        assert!(!client.is_handshaking() && !server.is_handshaking());
        client.writer().write_all(b"hello").unwrap();
        let mut wire = Vec::new();
        client.write_tls(&mut wire).unwrap();
        server.read_tls(&mut &wire[..]).unwrap();
        server.process_new_packets().unwrap();
        let mut bytes = [0; 5];
        server.reader().read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"hello");
    }
}
