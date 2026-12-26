use std::{collections::BTreeSet, fs, io::Read, net::IpAddr, path::Path};

use rcgen::{CertificateParams, KeyPair, PublicKeyData, PKCS_ECDSA_P256_SHA256};
use sha2::{Digest, Sha256};
use x509_parser::extensions::GeneralName;

pub struct WebCert {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub not_after: i64,
    pub sha256: String,
}

type Error = Box<dyn std::error::Error + Send + Sync>;

fn read_regular(path: &Path) -> Result<Vec<u8>, Error> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK)
            .bits() as i32);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err("web certificate material is not a regular file".into());
    }
    let mut bytes = Vec::new();
    file.take(65_537).read_to_end(&mut bytes)?;
    if bytes.len() > 65_536 {
        return Err("web certificate material is too large".into());
    }
    Ok(bytes)
}

fn certificate_names(cert: &x509_parser::certificate::X509Certificate<'_>)
    -> Result<BTreeSet<String>, Error> {
    let san = cert.subject_alternative_name()?.ok_or("certificate has no SAN")?;
    san.value.general_names.iter().map(|name| match name {
        GeneralName::DNSName(name) => Ok(format!("dns:{}", name.to_ascii_lowercase())),
        GeneralName::IPAddress(bytes) if bytes.len() == 4 => {
            Ok(format!("ip:{}", std::net::Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3])))
        }
        GeneralName::IPAddress(bytes) if bytes.len() == 16 => {
            let octets: [u8; 16] = (*bytes).try_into()?;
            Ok(format!("ip:{}", std::net::Ipv6Addr::from(octets)))
        }
        _ => Err("invalid certificate SAN".into()),
    }).collect()
}

fn requested_names(names: &[String]) -> BTreeSet<String> {
    names.iter().map(|name| match name.parse::<IpAddr>() {
        Ok(ip) => format!("ip:{ip}"),
        Err(_) => format!("dns:{}", name.to_ascii_lowercase()),
    }).collect()
}

fn inspect(der: &[u8], key: &KeyPair) -> Result<(i64, i64, BTreeSet<String>), Error> {
    let (rest, cert) = x509_parser::parse_x509_certificate(der)
        .map_err(|_| "invalid web certificate")?;
    if !rest.is_empty() || cert.public_key().raw != key.subject_public_key_info() {
        return Err("web certificate does not match key".into());
    }
    cert.verify_signature(None)?;
    Ok((cert.validity().not_before.timestamp(), cert.validity().not_after.timestamp(),
        certificate_names(&cert)?))
}

pub fn load_or_create(state_dir: &Path, names: &[String], now: i64) -> Result<WebCert, Error> {
    if names.is_empty() {
        return Err("web certificate requires at least one name".into());
    }
    let mut params = CertificateParams::new(names.to_vec())?;
    let dir = state_dir.join("web");
    match fs::create_dir(&dir) {
        Ok(()) => (),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.into()),
    }
    if !fs::symlink_metadata(&dir)?.file_type().is_dir() {
        return Err("web certificate directory must be a directory, not a symlink".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    let key_path = dir.join("web.key");
    let cert_path = dir.join("web.crt");
    let key_bytes = match read_regular(&key_path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => None,
        Err(error) => return Err(error),
    };
    let parsed = key_bytes.as_ref().map(|bytes| -> Result<KeyPair, Error> {
        let pem = std::str::from_utf8(bytes)?;
        Ok(KeyPair::from_pem_and_sign_algo(pem, &PKCS_ECDSA_P256_SHA256)?)
    }).transpose();
    let key = match parsed {
        Ok(Some(key)) => key,
        other => {
            if let Err(error) = other {
                eprintln!("web certificate: damaged key, recreating: {error}");
            }
            let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
            nova_pki::write_secret(&key_path, key.serialize_pem().as_bytes())?;
            key
        }
    };
    let existing = read_regular(&cert_path).and_then(|bytes| {
        let cert = pem::parse(bytes)?;
        if cert.tag() != "CERTIFICATE" {
            return Err("invalid web certificate PEM".into());
        }
        let der = cert.into_contents();
        let (start, end, sans) = inspect(&der, &key)?;
        Ok((der, start, end, sans))
    });
    let (cert_der, not_after) = match existing {
        Ok((der, start, end, sans)) if sans == requested_names(names)
            && (now < start || end.saturating_sub(now) > 30 * 86_400) => (der, end),
        existing => {
            if let Err(error) = &existing {
                if error.downcast_ref::<std::io::Error>()
                    .is_none_or(|e| e.kind() != std::io::ErrorKind::NotFound) {
                    eprintln!("web certificate: damaged certificate, recreating: {error}");
                }
            }
            let start = now.checked_sub(86_400).ok_or("certificate time overflow")?;
            let end = start.checked_add(397 * 86_400).ok_or("certificate time overflow")?;
            params.not_before = time::OffsetDateTime::from_unix_timestamp(start)?;
            params.not_after = time::OffsetDateTime::from_unix_timestamp(end)?;
            params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
            let cert = params.self_signed(&key)?;
            let der = cert.der().to_vec();
            inspect(&der, &key)?;
            nova_pki::write_secret(&cert_path, cert.pem().as_bytes())?;
            (der, end)
        }
    };
    let sha256 = Sha256::digest(&cert_der).iter().map(|b| format!("{b:02x}")).collect();
    Ok(WebCert { cert_der, key_der: key.serialize_der(), not_after, sha256 })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    #[test]
    fn creates_private_files_and_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let names = vec!["127.0.0.1".to_owned(), "nova.local".to_owned()];
        let first = load_or_create(dir.path(), &names, NOW).unwrap();
        let second = load_or_create(dir.path(), &names, NOW + 1).unwrap();
        assert_eq!(first.cert_der, second.cert_der);
        assert_eq!(first.key_der, second.key_der);
        assert_eq!(first.sha256.len(), 64);
        assert_eq!(first.sha256, second.sha256);
        let (start, end) = nova_pki::cert_validity(&first.cert_der).unwrap();
        assert_eq!(start, NOW - 86_400);
        assert_eq!(end - start, 397 * 86_400);
        assert_eq!(end, first.not_after);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.path().join("web")).unwrap().permissions().mode()
                & 0o777, 0o700);
            for name in ["web.key", "web.crt"] {
                assert_eq!(std::fs::metadata(dir.path().join("web").join(name))
                    .unwrap().permissions().mode() & 0o777, 0o600);
            }
        }
    }

    #[test]
    fn renews_on_boundary_and_name_change_without_changing_key() {
        let dir = tempfile::tempdir().unwrap();
        let names = vec!["127.0.0.1".to_owned()];
        let first = load_or_create(dir.path(), &names, NOW).unwrap();
        let before = load_or_create(dir.path(), &names, first.not_after - 30 * 86_400 - 1)
            .unwrap();
        assert_eq!(first.cert_der, before.cert_der);
        let renewed = load_or_create(dir.path(), &names, first.not_after - 30 * 86_400)
            .unwrap();
        assert_ne!(first.cert_der, renewed.cert_der);
        assert_eq!(first.key_der, renewed.key_der);
        let changed = load_or_create(dir.path(), &["localhost".into()], NOW + 1).unwrap();
        assert_ne!(changed.cert_der, renewed.cert_der);
        assert_eq!(changed.key_der, renewed.key_der);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_key_is_not_replaced() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let names = vec!["127.0.0.1".to_owned()];
        let first = load_or_create(dir.path(), &names, NOW).unwrap();
        let key = dir.path().join("web/web.key");
        let saved = dir.path().join("web/saved.key");
        std::fs::rename(&key, &saved).unwrap();
        symlink("saved.key", &key).unwrap();
        assert!(load_or_create(dir.path(), &names, NOW + 1).is_err());
        assert!(std::fs::symlink_metadata(&key).unwrap().file_type().is_symlink());
        std::fs::rename(&saved, &key).unwrap();
        let recovered = load_or_create(dir.path(), &names, NOW + 2).unwrap();
        assert_eq!(first.sha256, recovered.sha256);
        assert_eq!(first.key_der, recovered.key_der);
    }

    #[test]
    fn damaged_files_are_recreated() {
        let dir = tempfile::tempdir().unwrap();
        let names = vec!["127.0.0.1".to_owned()];
        let first = load_or_create(dir.path(), &names, NOW).unwrap();
        std::fs::write(dir.path().join("web/web.crt"), b"damaged").unwrap();
        let repaired = load_or_create(dir.path(), &names, NOW + 1).unwrap();
        assert_ne!(first.cert_der, repaired.cert_der);
        assert_eq!(first.key_der, repaired.key_der);
        std::fs::write(dir.path().join("web/web.key"), b"damaged").unwrap();
        let replaced = load_or_create(dir.path(), &names, NOW + 2).unwrap();
        assert_ne!(repaired.key_der, replaced.key_der);
        assert_ne!(repaired.cert_der, replaced.cert_der);
    }
}
