use std::path::Path;

use aws_lc_rs::signature::{UnparsedPublicKey, ML_DSA_87};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyUsagePurpose, PublicKeyData, SanType, SerialNumber, SignatureAlgorithm,
    PKCS_ML_DSA_87,
};
use rustls_pki_types::CertificateDer;
use time::OffsetDateTime;
use x509_parser::prelude::FromDer;

use crate::identity::{validate_id, Role, ID_URI_PREFIX, ROLE_URI_PREFIX};
use crate::key::{sha384_hex, stage, sync_dir};

#[cfg(test)]
type Hook = std::cell::RefCell<Option<Box<dyn Fn()>>>;
#[cfg(test)]
thread_local! {
    /// Test hook run in `Ca::save` between staging and linking.
    static BEFORE_LINK: Hook = const { std::cell::RefCell::new(None) };
}
use crate::{Error, PkiKey, CA_VALIDITY_DAYS, CLIENT_CERT_DAYS, CLOCK_SKEW_SECS, SERVER_CERT_DAYS};

const ML_DSA_87_OID: &str = "2.16.840.1.101.3.4.3.19";
/// CA certificate file name inside the CA directory.
pub const CA_CERT_FILE: &str = "ca.crt";
/// CA private key file name inside the CA directory.
pub const CA_KEY_FILE: &str = "ca.key";

/// A certificate issued by the [`Ca`].
#[derive(Debug, Clone)]
pub struct IssuedCert {
    pub der: Vec<u8>,
    /// Lowercase hex of the 20-byte serial. This is the key for `Store::cert_status` and the
    /// `certificates.serial` column of nova-core.
    pub serial: String,
    /// Lowercase hex SHA-384 of the certificate DER.
    pub fingerprint: String,
    /// UTC Unix seconds.
    pub not_before: i64,
    pub not_after: i64,
}

/// The core's self-signed ML-DSA-87 CA. Files in a directory: `ca.crt` (PEM) and `ca.key`
/// (PKCS#8 PEM, mode `0600` on Unix).
pub struct Ca {
    cert_der: Vec<u8>,
    key: PkiKey,
}

impl std::fmt::Debug for Ca {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ca { .. }")
    }
}

fn ts(secs: i64) -> Result<OffsetDateTime, Error> {
    OffsetDateTime::from_unix_timestamp(secs).map_err(|_| Error::Time)
}

fn serial() -> Result<(SerialNumber, String), Error> {
    let mut b = [0u8; 20];
    aws_lc_rs::rand::fill(&mut b).map_err(|_| Error::Rcgen("random failure".into()))?;
    // Top bit clear (positive) and bit 6 set: the DER integer keeps exactly 20 bytes, so the hex
    // string is a stable key.
    b[0] = (b[0] & 0x7f) | 0x40;
    let hex = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok((SerialNumber::from_slice(&b), hex))
}

fn dn(cn: &str) -> DistinguishedName {
    let mut d = DistinguishedName::new();
    d.push(DnType::CommonName, cn);
    d
}

impl Ca {
    /// Generate a new CA valid from `now - 5 min` for [`CA_VALIDITY_DAYS`] (UTC Unix seconds).
    pub fn generate(now: i64) -> Result<Self, Error> {
        Self::generate_named(now, "nova core CA")
    }

    /// Generate a successor with a subject distinct from the current CA.
    pub fn generate_next(now: i64, current: &Ca) -> Result<Self, Error> {
        let fingerprint = current.key.spki_fingerprint();
        let mut name = format!("nova core CA {}", &fingerprint[..8]);
        let (_, cert) = x509_parser::parse_x509_certificate(current.cert_der())
            .map_err(|_| Error::InvalidMaterial("CA certificate unreadable".into()))?;
        while cert.subject().iter_common_name().any(|cn| cn.as_str() == Ok(name.as_str())) {
            name.push('2');
        }
        Self::generate_named(now, &name)
    }

    fn generate_named(now: i64, name: &str) -> Result<Self, Error> {
        let key = PkiKey::generate()?;
        let mut p = CertificateParams::default();
        p.distinguished_name = dn(name);
        p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        p.not_before = ts(now - CLOCK_SKEW_SECS)?;
        p.not_after = ts(now + CA_VALIDITY_DAYS * 86_400)?;
        p.serial_number = Some(serial()?.0);
        let cert = p.self_signed(&key.kp)?;
        Ok(Self {
            cert_der: cert.der().to_vec(),
            key,
        })
    }

    /// Save a successor in the `next` directory without replacing existing material.
    pub fn save_next(&self, dir: &Path) -> Result<(), Error> {
        let next = dir.join("next");
        match std::fs::create_dir(&next) {
            Ok(()) => sync_dir(&next),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        self.save(&next)
    }

    /// Load the successor from the `next` directory.
    pub fn load_next(dir: &Path) -> Result<Self, Error> {
        Self::load(&dir.join("next"))
    }

    /// Write `ca.crt` and `ca.key` (key `0600`) into `dir`, which must exist. Refuses with
    /// [`Error::CaExists`] when either file is already there (there is no replace; rotating the
    /// CA is a manual procedure). Both files are staged as fsynced temp files in `dir`, then
    /// moved into place without clobbering, so a new key is never paired with an old cert.
    pub fn save(&self, dir: &Path) -> Result<(), Error> {
        let (key_path, cert_path) = (dir.join(CA_KEY_FILE), dir.join(CA_CERT_FILE));
        let present = |p: &Path| std::fs::symlink_metadata(p).is_ok();
        match (present(&key_path), present(&cert_path)) {
            (false, false) => {}
            (true, false) => return Err(Error::IncompleteCa(dir.display().to_string())),
            _ => return Err(Error::CaExists(dir.display().to_string())),
        }
        let key = stage(&key_path, self.key.to_pem().as_bytes(), 0o600)?;
        let cert = stage(&cert_path, self.cert_pem().as_bytes(), 0o644)?;
        #[cfg(test)]
        BEFORE_LINK.with(|h| {
            if let Some(f) = h.borrow().as_ref() {
                f()
            }
        });
        let exists = |e: Error| match e {
            Error::Io(io) if io.kind() == std::io::ErrorKind::AlreadyExists => {
                Error::CaExists(dir.display().to_string())
            }
            e => e,
        };
        key.link_new(&key_path).map_err(exists)?;
        if let Err(e) = cert.link_new(&cert_path) {
            // Do not leave a lone key behind.
            let _ = std::fs::remove_file(&key_path);
            return Err(exists(e));
        }
        sync_dir(&key_path);
        Ok(())
    }

    /// Load `ca.crt` and `ca.key` from `dir`; refuses a certificate that is not a CA or does
    /// not match the key.
    pub fn load(dir: &Path) -> Result<Self, Error> {
        let key = PkiKey::load(&dir.join(CA_KEY_FILE))?;
        let pem_text = match std::fs::read_to_string(dir.join(CA_CERT_FILE)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::IncompleteCa(dir.display().to_string()));
            }
            r => r?,
        };
        let cert_der = pem::parse(pem_text)
            .map_err(|e| Error::InvalidMaterial(format!("{CA_CERT_FILE}: {e}")))?
            .into_contents();
        let (_, x) = x509_parser::parse_x509_certificate(&cert_der)
            .map_err(|_| Error::InvalidMaterial(format!("{CA_CERT_FILE} is not a certificate")))?;
        if !x.is_ca() || x.public_key().raw != key.spki_der().as_slice() {
            return Err(Error::InvalidMaterial(format!(
                "{CA_CERT_FILE} is not a CA certificate for {CA_KEY_FILE}"
            )));
        }
        Ok(Self { cert_der, key })
    }

    pub fn cert_der(&self) -> &[u8] {
        &self.cert_der
    }

    pub fn cert_pem(&self) -> String {
        pem::encode(&pem::Pem::new("CERTIFICATE", self.cert_der.clone()))
    }

    /// The CA certificate's `(not_before, not_after)` in UTC Unix seconds.
    fn window(&self) -> Result<(i64, i64), Error> {
        let (_, x) = x509_parser::parse_x509_certificate(&self.cert_der)
            .map_err(|_| Error::InvalidMaterial("CA certificate unreadable".into()))?;
        let v = x.validity();
        Ok((v.not_before.timestamp(), v.not_after.timestamp()))
    }

    /// ML-DSA-87 signature by the CA key over `msg` (the pairing bundle, design §4.2 step 6).
    /// Verify with [`crate::verify_ca_signature`] and the CA certificate.
    pub fn sign_message(&self, msg: &[u8]) -> Result<Vec<u8>, Error> {
        use rcgen::SigningKey;
        Ok(self.key.kp.sign(msg)?)
    }

    fn issuer(&self) -> Result<Issuer<'static, &rcgen::KeyPair>, Error> {
        Ok(Issuer::from_ca_cert_der(
            &CertificateDer::from(self.cert_der.as_slice()),
            &self.key.kp,
        )?)
    }

    /// Issue a client certificate for the public key in `csr_der` (design §4.2 steps 5-6: the
    /// client sends a CSR made with its own key; the signature proves possession). Subject and
    /// extensions requested in the CSR are ignored. Valid from `now - 5 min` until
    /// `now + 30 days`; SAN URIs `urn:nova:id:<id>` and `urn:nova:role:<role>`; EKU clientAuth.
    pub fn issue_client(
        &self,
        csr_der: &[u8],
        id: &str,
        role: Role,
        now: i64,
    ) -> Result<IssuedCert, Error> {
        validate_id(id, role).map_err(Error::InvalidId)?;
        let spki = parse_csr(csr_der)?;
        let mut p = CertificateParams::default();
        p.distinguished_name = dn("nova node");
        p.subject_alt_names = vec![
            uri(&format!("{ID_URI_PREFIX}{id}"))?,
            uri(&format!("{ROLE_URI_PREFIX}{}", role.as_str()))?,
        ];
        p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        self.sign(p, &spki, now, CLIENT_CERT_DAYS)
    }

    /// Issue the core's TLS server certificate for `names` (DNS names or IP addresses), EKU
    /// serverAuth, valid [`SERVER_CERT_DAYS`], for the public key of `server_key`.
    pub fn issue_server(
        &self,
        names: &[String],
        server_key: &PkiKey,
        now: i64,
    ) -> Result<IssuedCert, Error> {
        self.issue_server_with_start(names, server_key, now, None)
    }

    /// Renew a verified leaf, retaining its original not-before time.
    pub fn renew_server(
        &self,
        old_der: &[u8],
        server_key: &PkiKey,
        now: i64,
    ) -> Result<IssuedCert, Error> {
        let names = self.server_names_verified(old_der, server_key, now, true)?;
        let (not_before, _) = crate::cert_validity(old_der)?;
        self.issue_server_with_start(&names, server_key, now, Some(not_before))
    }

    fn issue_server_with_start(
        &self,
        names: &[String],
        server_key: &PkiKey,
        now: i64,
        not_before: Option<i64>,
    ) -> Result<IssuedCert, Error> {
        if names.is_empty() {
            return Err(Error::InvalidMaterial("no server names".into()));
        }
        let mut p = CertificateParams::new(names.to_vec())?;
        p.distinguished_name = dn("nova core");
        p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        let spki = Ml87PublicKey(server_key.kp.public_key_raw().to_vec());
        self.sign_with_start(p, &spki, now, SERVER_CERT_DAYS, not_before)
    }

    /// Reissue a verified server leaf with all existing DNS/IP SANs and the supplied additions.
    /// Reject unsupported SAN kinds instead of silently dropping them.
    pub fn reissue_server(
        &self,
        old_der: &[u8],
        names: &[String],
        server_key: &PkiKey,
        now: i64,
    ) -> Result<(IssuedCert, Vec<String>), Error> {
        let mut all = self.server_names_verified(old_der, server_key, now, false)?;
        let invalid = |message: &str| Error::InvalidMaterial(message.into());
        for name in names {
            rustls_pki_types::ServerName::try_from(name.clone())
                .map_err(|_| invalid("invalid server DNS name or IP address"))?;
            if !all.contains(name) { all.push(name.clone()); }
        }
        let issued = self.issue_server(&all, server_key, now)?;
        Ok((issued, all))
    }

    /// Verify a server leaf and extract its DNS/IP names. When `allow_expired` is true,
    /// the chain is checked at the last valid second for an expired leaf only.
    pub fn server_names_verified(
        &self,
        old_der: &[u8],
        server_key: &PkiKey,
        now: i64,
        allow_expired: bool,
    ) -> Result<Vec<String>, Error> {
        use x509_parser::extensions::GeneralName;
        let invalid = |message: &str| Error::InvalidMaterial(message.into());
        let (_, old) = x509_parser::parse_x509_certificate(old_der)
            .map_err(|_| invalid("server certificate unreadable"))?;
        if old.public_key().raw != server_key.spki_der() {
            return Err(invalid("server certificate does not match server key"));
        }
        let cert = CertificateDer::from(old_der);
        let ca_der = CertificateDer::from(self.cert_der.as_slice());
        let anchor = webpki::anchor_from_trusted_cert(&ca_der)
            .map_err(|_| invalid("invalid CA certificate"))?;
        let leaf = webpki::EndEntityCert::try_from(&cert)
            .map_err(|_| invalid("server certificate unreadable"))?;
        let not_before = old.validity().not_before.timestamp();
        let not_after = old.validity().not_after.timestamp();
        if now < not_before || not_after <= not_before {
            return Err(invalid("server certificate is not yet valid or has an invalid validity window"));
        }
        let verify_at = if allow_expired && now >= not_after {
            not_after - 1
        } else {
            now
        };
        let secs = u64::try_from(verify_at).map_err(|_| Error::Time)?;
        leaf.verify_for_usage(
            &[webpki::aws_lc_rs::ML_DSA_87], &[anchor], &[],
            rustls_pki_types::UnixTime::since_unix_epoch(std::time::Duration::from_secs(secs)),
            webpki::KeyUsage::server_auth(), None, None,
        ).map_err(|_| invalid("server certificate is not currently valid for this CA"))?;
        let san = old.subject_alternative_name()
            .map_err(|_| invalid("invalid server subject alternative names"))?
            .ok_or_else(|| invalid("server certificate has no subject alternative names"))?;
        let mut all = Vec::new();
        for name in &san.value.general_names {
            let name = match name {
                GeneralName::DNSName(name) => (*name).to_string(),
                GeneralName::IPAddress(bytes) => match *bytes {
                    [a, b, c, d] => std::net::Ipv4Addr::new(*a, *b, *c, *d).to_string(),
                    bytes if bytes.len() == 16 => {
                        let octets: [u8; 16] = bytes.try_into().map_err(|_| invalid("invalid IP SAN"))?;
                        std::net::Ipv6Addr::from(octets).to_string()
                    }
                    _ => return Err(invalid("invalid IP SAN")),
                },
                _ => return Err(invalid("unsupported server subject alternative name")),
            };
            if !all.contains(&name) { all.push(name); }
        }
        Ok(all)
    }

    fn sign(
        &self,
        p: CertificateParams,
        spki: &Ml87PublicKey,
        now: i64,
        days: i64,
    ) -> Result<IssuedCert, Error> {
        self.sign_with_start(p, spki, now, days, None)
    }

    fn sign_with_start(
        &self,
        mut p: CertificateParams,
        spki: &Ml87PublicKey,
        now: i64,
        days: i64,
        not_before: Option<i64>,
    ) -> Result<IssuedCert, Error> {
        let (sn, serial) = serial()?;
        p.serial_number = Some(sn);
        p.is_ca = IsCa::ExplicitNoCa;
        let (ca_nb, ca_na) = self.window()?;
        if now < ca_nb || now > ca_na {
            return Err(Error::CaNotValid);
        }
        if not_before.is_some_and(|start| start < ca_nb || start > now) {
            return Err(Error::InvalidMaterial("server not-before outside CA window".into()));
        }
        // Never outlive the CA: not_after is clamped to the CA's not_after (not refused).
        let (nb, na) = (
            not_before.unwrap_or_else(|| (now - CLOCK_SKEW_SECS).max(ca_nb)),
            (now + days * 86_400).min(ca_na),
        );
        p.not_before = ts(nb)?;
        p.not_after = ts(na)?;
        let cert = p.signed_by(spki, &self.issuer()?)?;
        let der = cert.der().to_vec();
        Ok(IssuedCert {
            fingerprint: sha384_hex(&der),
            der,
            serial,
            not_before: nb,
            not_after: na,
        })
    }
}

/// A bare ML-DSA-87 public key (rcgen cannot parse ML-DSA SubjectPublicKeyInfo itself).
struct Ml87PublicKey(Vec<u8>);

impl PublicKeyData for Ml87PublicKey {
    fn der_bytes(&self) -> &[u8] {
        &self.0
    }
    fn algorithm(&self) -> &'static SignatureAlgorithm {
        &PKCS_ML_DSA_87
    }
}

fn uri(s: &str) -> Result<SanType, Error> {
    Ok(SanType::URI(s.try_into().map_err(|_| {
        Error::InvalidId(format!("not representable as URI: {s}"))
    })?))
}

/// Verify an ML-DSA-87 CSR (self-signature included) and return its public key.
fn parse_csr(der: &[u8]) -> Result<Ml87PublicKey, Error> {
    let bad = |m: &str| Error::InvalidCsr(m.to_string());
    let (rest, csr) = x509_parser::certification_request::X509CertificationRequest::from_der(der)
        .map_err(|_| bad("not a PKCS#10 request"))?;
    if !rest.is_empty() {
        return Err(bad("trailing bytes"));
    }
    if csr.signature_algorithm.algorithm.to_id_string() != ML_DSA_87_OID {
        return Err(bad("signature algorithm is not ML-DSA-87"));
    }
    let info = &csr.certification_request_info;
    if info.subject_pki.algorithm.algorithm.to_id_string() != ML_DSA_87_OID {
        return Err(bad("public key is not ML-DSA-87"));
    }
    UnparsedPublicKey::new(
        &ML_DSA_87,
        info.subject_pki.subject_public_key.data.as_ref(),
    )
    .verify(info.raw, csr.signature_value.data.as_ref())
    .map_err(|_| bad("signature does not verify"))?;
    Ok(Ml87PublicKey(
        info.subject_pki.subject_public_key.data.to_vec(),
    ))
}

/// SHA-384 (hex) fingerprint of the public key in a verified CSR: the value to compare with
/// the fingerprint approved for a pending node (design §4.2 steps 4-5; SHA-384 replaces the
/// SHA-256 of the original text under CNSA 2.0, same input as [`PkiKey::spki_fingerprint`]).
pub fn csr_fingerprint(csr_der: &[u8]) -> Result<String, Error> {
    parse_csr(csr_der)?;
    let (_, csr) = x509_parser::certification_request::X509CertificationRequest::from_der(csr_der)
        .map_err(|_| Error::InvalidCsr("not a PKCS#10 request".into()))?;
    Ok(sha384_hex(csr.certification_request_info.subject_pki.raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    fn plant_before_link(path: std::path::PathBuf) {
        BEFORE_LINK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || std::fs::write(&path, b"x").unwrap()));
        });
    }

    #[test]
    fn key_link_failure_leaves_no_temp_files() {
        let d = tempfile::tempdir().unwrap();
        let key_path = d.path().join(CA_KEY_FILE);
        plant_before_link(key_path.clone());
        let r = Ca::generate(1_800_000_000).unwrap().save(d.path());
        BEFORE_LINK.with(|h| *h.borrow_mut() = None);
        assert!(matches!(r, Err(Error::CaExists(_))), "{r:?}");
        assert_eq!(names(d.path()), vec![CA_KEY_FILE.to_string()]);
        assert_eq!(std::fs::read(&key_path).unwrap(), b"x");
    }

    #[test]
    fn cert_link_failure_removes_key_and_temps() {
        let d = tempfile::tempdir().unwrap();
        plant_before_link(d.path().join(CA_CERT_FILE));
        let r = Ca::generate(1_800_000_000).unwrap().save(d.path());
        BEFORE_LINK.with(|h| *h.borrow_mut() = None);
        assert!(matches!(r, Err(Error::CaExists(_))), "{r:?}");
        assert_eq!(names(d.path()), vec![CA_CERT_FILE.to_string()]);
    }

    #[test]
    fn next_key_link_failure_keeps_current_ca() {
        let d = tempfile::tempdir().unwrap();
        let current = Ca::generate(1_800_000_000).unwrap();
        current.save(d.path()).unwrap();
        std::fs::create_dir(d.path().join("next")).unwrap();
        plant_before_link(d.path().join("next").join(CA_KEY_FILE));
        let next = Ca::generate_next(1_800_000_001, &current).unwrap();
        let result = next.save_next(d.path());
        BEFORE_LINK.with(|h| *h.borrow_mut() = None);
        assert!(matches!(result, Err(Error::CaExists(_))));
        assert_eq!(names(&d.path().join("next")), vec![CA_KEY_FILE.to_string()]);
        assert_eq!(Ca::load(d.path()).unwrap().cert_der(), current.cert_der());
    }

    #[test]
    fn next_save_link_failure_keeps_current_ca() {
        let d = tempfile::tempdir().unwrap();
        let current = Ca::generate(1_800_000_000).unwrap();
        current.save(d.path()).unwrap();
        std::fs::create_dir(d.path().join("next")).unwrap();
        plant_before_link(d.path().join("next").join(CA_CERT_FILE));
        let next = Ca::generate_next(1_800_000_001, &current).unwrap();
        let result = next.save_next(d.path());
        BEFORE_LINK.with(|h| *h.borrow_mut() = None);
        assert!(matches!(result, Err(Error::CaExists(_))));
        assert_eq!(names(&d.path().join("next")), vec![CA_CERT_FILE.to_string()]);
        assert_eq!(Ca::load(d.path()).unwrap().cert_der(), current.cert_der());
    }

    #[test]
    fn save_and_load_work_without_hard_links() {
        crate::key::FORCE_NO_HARD_LINK.with(|f| f.set(true));
        let d = tempfile::tempdir().unwrap();
        let ca = Ca::generate(1_800_000_000).unwrap();
        let saved = ca.save(d.path());
        let again = ca.save(d.path());
        crate::key::FORCE_NO_HARD_LINK.with(|f| f.set(false));
        saved.unwrap();
        assert!(matches!(again, Err(Error::CaExists(_))));
        assert_eq!(Ca::load(d.path()).unwrap().cert_der(), ca.cert_der());
        assert_eq!(names(d.path()), vec![CA_CERT_FILE, CA_KEY_FILE]);
    }
}
