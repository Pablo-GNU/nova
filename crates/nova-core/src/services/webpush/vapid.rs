use super::{encrypt, Error, Receiver};
use aws_lc_rs::{rand, signature::{self, KeyPair}};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use std::{fmt, fs, io::{self, Read, Write}, path::Path, time::Duration};

pub struct Subscription { endpoint: String, receiver: Receiver }
impl fmt::Debug for Subscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("Subscription { .. }") }
}

// Only DNS names are accepted, avoiding URL authority parsing ambiguities and host lookalikes.
pub(super) fn origin(endpoint: &str) -> Result<&str, Error> {
    if endpoint.len() > 1024 || !endpoint.bytes().all(|c| (0x21..=0x7e).contains(&c))
        || endpoint.contains(['#', '\\']) {
        return Err(Error::InvalidEndpoint);
    }
    let rest = endpoint.strip_prefix("https://").ok_or(Error::InvalidEndpoint)?;
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let host = &rest[..end];
    if host.len() > 253 || host.split('.').any(|label| {
        label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-')
            || !label.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    }) {
        return Err(Error::InvalidEndpoint);
    }
    let lower = host.to_ascii_lowercase();
    if lower != "web.push.apple.com" && !lower.ends_with(".push.apple.com") {
        return Err(Error::InvalidEndpoint);
    }
    Ok(&endpoint[..8 + end])
}

impl Subscription {
    pub fn parse(json: &serde_json::Value) -> Result<Self, Error> {
        let endpoint = json.get("endpoint").and_then(|v| v.as_str())
            .ok_or(Error::InvalidSubscription)?;
        origin(endpoint)?;
        endpoint.parse::<hyper::Uri>().map_err(|_| Error::InvalidEndpoint)?;
        let keys = json.get("keys").ok_or(Error::InvalidSubscription)?;
        let public = keys.get("p256dh").and_then(|v| v.as_str())
            .ok_or(Error::InvalidSubscription)?;
        let auth = keys.get("auth").and_then(|v| v.as_str())
            .ok_or(Error::InvalidSubscription)?;
        Ok(Self { endpoint: endpoint.to_owned(), receiver: Receiver::new(public, auth)? })
    }
    pub fn endpoint(&self) -> &str { &self.endpoint }
}

pub struct Vapid { key: signature::EcdsaKeyPair, pub public_key: String }
impl fmt::Debug for Vapid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("Vapid { .. }") }
}

#[derive(Debug, thiserror::Error)]
pub enum VapidError {
    #[error("VAPID key file: {0}")]
    Io(#[from] io::Error),
    #[error("invalid VAPID key file")]
    InvalidKey,
    #[error("VAPID cryptographic failure")]
    Crypto,
    #[error("private file permissions cannot be verified")]
    Unsupported,
}

#[cfg(unix)]
fn read_key(path: &Path) -> Result<Vec<u8>, VapidError> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut options = fs::OpenOptions::new();
    options.read(true).custom_flags(
        (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32);
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.permissions().mode() & 0o7777 != 0o600 {
        return Err(VapidError::InvalidKey);
    }
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 { return Err(VapidError::InvalidKey); }
    Ok(bytes)
}

#[cfg(not(unix))]
fn read_key(_: &Path) -> Result<Vec<u8>, VapidError> { Err(VapidError::Unsupported) }

#[cfg(unix)]
fn publish(path: &Path, bytes: &[u8]) -> Result<(), VapidError> {
    use std::os::unix::fs::OpenOptionsExt;
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut random = [0; 16];
    rand::fill(&mut random).map_err(|_| VapidError::Crypto)?;
    let name = B64.encode(random);
    let temporary = dir.join(format!(".vapid-{name}.tmp"));
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
        .open(&temporary)?;
    let result = (|| -> Result<(), VapidError> {
        file.write_all(bytes)?;
        file.sync_all()?;
        match fs::hard_link(&temporary, path) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        Ok(())
    })();
    drop(file);
    let cleanup = fs::remove_file(&temporary);
    result?;
    cleanup?;
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
fn publish(_: &Path, _: &[u8]) -> Result<(), VapidError> { Err(VapidError::Unsupported) }

impl Vapid {
    pub fn load_or_create(path: &Path) -> Result<Self, VapidError> {
        let bytes = match read_key(path) {
            Ok(bytes) => bytes,
            Err(VapidError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
                let rng = rand::SystemRandom::new();
                let generated = signature::EcdsaKeyPair::generate_pkcs8(
                    &signature::ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
                    .map_err(|_| VapidError::Crypto)?;
                publish(path, generated.as_ref())?;
                read_key(path)?
            }
            Err(e) => return Err(e),
        };
        let key = signature::EcdsaKeyPair::from_pkcs8(
            &signature::ECDSA_P256_SHA256_FIXED_SIGNING, &bytes)
            .map_err(|_| VapidError::InvalidKey)?;
        let public_key = B64.encode(key.public_key().as_ref());
        Ok(Self { key, public_key })
    }
    pub fn token(&self, audience: &str, subject: &str, now: i64) -> Result<String, Error> {
        if origin(audience)? != audience { return Err(Error::InvalidEndpoint); }
        let exp = now.checked_add(12 * 60 * 60).ok_or(Error::Crypto)?;
        let claims = serde_json::json!({"aud": audience, "exp": exp, "sub": subject});
        let input = format!("{}.{}", B64.encode(br#"{"typ":"JWT","alg":"ES256"}"#),
            B64.encode(serde_json::to_vec(&claims).map_err(|_| Error::Crypto)?));
        let sig = self.key.sign(&rand::SystemRandom::new(), input.as_bytes())
            .map_err(|_| Error::Crypto)?;
        Ok(format!("{input}.{}", B64.encode(sig.as_ref())))
    }
}

#[derive(Debug)]
pub enum Urgency { Low, Normal, High }
pub struct Request { pub url: String, pub headers: Vec<(&'static str, String)>, pub body: Vec<u8> }
impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("Request { .. }") }
}
pub fn request(to: &Subscription, plain: &[u8], vapid: &Vapid, subject: &str, ttl: u32,
    urgency: Urgency, now: i64) -> Result<Request, Error> {
    let token = vapid.token(origin(&to.endpoint)?, subject, now)?;
    let urgency = match urgency { Urgency::Low => "low", Urgency::Normal => "normal",
        Urgency::High => "high" };
    Ok(Request { url: to.endpoint.clone(), headers: vec![
        ("Authorization", format!("vapid t={token}, k={}", vapid.public_key)),
        ("Content-Encoding", "aes128gcm".into()),
        ("Content-Type", "application/octet-stream".into()),
        ("TTL", ttl.to_string()), ("Urgency", urgency.into()),
    ], body: encrypt(plain, &to.receiver)? })
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome { Delivered, Gone, Retry(Option<Duration>), Rejected, Local }
pub fn classify(status: u16, retry_after: Option<&str>) -> Outcome {
    match status {
        200..=299 => Outcome::Delivered,
        404 | 410 => Outcome::Gone,
        408 | 429 | 500..=599 => {
            let delay = retry_after
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|seconds| (1..=3600).contains(seconds))
                .map(Duration::from_secs);
            Outcome::Retry(delay)
        }
        _ => Outcome::Rejected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::{agreement, signature};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
    use serde_json::json;

    fn sub(endpoint: &str) -> serde_json::Value {
        let key = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        json!({"endpoint": endpoint, "keys": {
            "p256dh": B64.encode(key.compute_public_key().unwrap().as_ref()),
            "auth": B64.encode([7; 16]) }, "expirationTime": null})
    }

    #[test]
    fn endpoints_and_debug() {
        for endpoint in ["https://web.push.apple.com/path?token=123",
            "https://a.push.apple.com/abc", "https://web.push.apple.com"] {
            let value = sub(endpoint);
            let parsed = Subscription::parse(&value).unwrap();
            assert_eq!(parsed.endpoint(), endpoint);
            let debug = format!("{parsed:?}");
            assert!(!debug.contains(endpoint));
            assert!(!debug.contains(value["keys"]["auth"].as_str().unwrap()));
            assert!(!debug.contains(value["keys"]["p256dh"].as_str().unwrap()));
        }
        for endpoint in ["http://web.push.apple.com/x", "https://web.push.apple.com:443/x",
            "https://user@web.push.apple.com/x", "https://web.push.apple.com.example.org/x",
            "https://xpush.apple.com/x", "https://web.push.apple.com/#frag",
            "https://web.push.apple.com/a\n", "https://web.push.apple.com/a b",
            "https://.push.apple.com/", "https://a..push.apple.com/",
            "https://web.push.apple.com\\@evil/x",
            &format!("https://web.push.apple.com/{}", "a".repeat(1024))] {
            assert!(Subscription::parse(&sub(endpoint)).is_err(), "{endpoint:?}");
        }
        assert!(Subscription::parse(&json!({"endpoint": "https://web.push.apple.com"})).is_err());
        let mut bad = sub("https://web.push.apple.com");
        bad["keys"]["auth"] = json!("invalid!");
        assert!(Subscription::parse(&bad).is_err());
    }

    #[test]
    fn rejects_endpoint_that_is_not_a_hyper_uri() {
        let endpoint = (33u8..=126).map(|c| format!("https://web.push.apple.com/{}", c as char))
            .find(|url| origin(url).is_ok() && url.parse::<hyper::Uri>().is_err())
            .expect("an endpoint accepted by origin but rejected by hyper");
        assert_eq!(Subscription::parse(&sub(&endpoint)).unwrap_err(), Error::InvalidEndpoint);
    }

    #[test]
    fn retry_without_header_has_no_delay() {
        assert_eq!(format!("{:?}", classify(429, None)), "Retry(None)");
    }

    #[test]
    fn retry_after_seconds_are_bounded() {
        for (header, expected) in [(None, None), (Some("5"), Some(5)), (Some("1"), Some(1)),
            (Some("3600"), Some(3600)), (Some("0"), None), (Some("3601"), None),
            (Some("soon"), None), (Some("Wed, 21 Oct 2015 07:28:00 GMT"), None),
            (Some("+5"), None), (Some(""), None)] {
            assert_eq!(classify(429, header), Outcome::Retry(expected.map(Duration::from_secs)));
        }
        assert_eq!(classify(201, Some("5")), Outcome::Delivered);
    }

    #[cfg(unix)]
    #[test]
    fn tokens_headers_and_classification() {
        let dir = tempfile::tempdir().unwrap();
        let vapid = Vapid::load_or_create(&dir.path().join("vapid.key")).unwrap();
        assert!(!format!("{vapid:?}").contains(&vapid.public_key));
        let endpoint = "https://web.push.apple.com/abc";
        let subscription = Subscription::parse(&sub(endpoint)).unwrap();
        for (urgency, expected) in [(Urgency::Low, "low"), (Urgency::Normal, "normal"),
            (Urgency::High, "high")] {
            let req = request(&subscription, b"hello", &vapid, "mailto:a@example.com", 42,
                urgency, 1000).unwrap();
            assert_eq!(req.url, endpoint);
            assert!(!req.body.is_empty());
            assert_eq!(format!("{req:?}"), "Request { .. }");
            let headers: std::collections::HashMap<_, _> = req.headers.into_iter().collect();
            assert_eq!(headers.len(), 5);
            assert_eq!(headers["Content-Encoding"], "aes128gcm");
            assert_eq!(headers["Content-Type"], "application/octet-stream");
            assert_eq!(headers["TTL"], "42");
            assert_eq!(headers["Urgency"], expected);
            let auth = &headers["Authorization"];
            let token = auth.strip_prefix("vapid t=").unwrap()
                .strip_suffix(&format!(", k={}", vapid.public_key)).unwrap();
            let parts: Vec<_> = token.split('.').collect();
            assert_eq!(parts.len(), 3);
            assert_eq!(serde_json::from_slice::<serde_json::Value>(&B64.decode(parts[0]).unwrap())
                .unwrap(), json!({"typ":"JWT", "alg":"ES256"}));
            assert_eq!(serde_json::from_slice::<serde_json::Value>(&B64.decode(parts[1]).unwrap())
                .unwrap(), json!({"aud":"https://web.push.apple.com", "exp":44200,
                    "sub":"mailto:a@example.com"}));
            let key = B64.decode(&vapid.public_key).unwrap();
            let verify = signature::UnparsedPublicKey::new(
                &signature::ECDSA_P256_SHA256_FIXED, key);
            let sig = B64.decode(parts[2]).unwrap();
            verify.verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig).unwrap();
            let changed = B64.encode(br#"{"aud":"https://evil","exp":44200,"sub":"x"}"#);
            assert!(verify.verify(format!("{}.{changed}", parts[0]).as_bytes(), &sig).is_err());
        }
        for (status, outcome) in [(200, Outcome::Delivered), (201, Outcome::Delivered),
            (299, Outcome::Delivered), (400, Outcome::Rejected), (403, Outcome::Rejected),
            (404, Outcome::Gone), (408, Outcome::Retry(None)), (410, Outcome::Gone),
            (413, Outcome::Rejected), (429, Outcome::Retry(None)), (500, Outcome::Retry(None))] {
            assert_eq!(classify(status, None), outcome);
        }
        assert!(vapid.token("https://web.push.apple.com", "x", i64::MAX).is_err());
        assert_eq!(format!("{:?}", Urgency::High), "High");
        assert_eq!(format!("{:?}", Outcome::Retry(None)), "Retry(None)");
        assert_eq!(format!("{:?}", Error::InvalidEndpoint), "InvalidEndpoint");
        assert!(!format!("{:?}", VapidError::InvalidKey).contains(&vapid.public_key));
    }

    #[cfg(unix)]
    #[test]
    fn files_safe_and_concurrent() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vapid.key");
        let keys = std::thread::scope(|s| {
            let a = s.spawn(|| Vapid::load_or_create(&path).unwrap().public_key);
            let b = s.spawn(|| Vapid::load_or_create(&path).unwrap().public_key);
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_eq!(keys.0, keys.1);
        assert_eq!(Vapid::load_or_create(&path).unwrap().public_key, keys.0);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777, 0o600);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert!(Vapid::load_or_create(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(&path, b"bad").unwrap();
        assert!(Vapid::load_or_create(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"bad");
        let link = dir.path().join("link");
        symlink(&path, &link).unwrap();
        assert!(Vapid::load_or_create(&link).is_err());
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        std::fs::write(&path, vec![0; 4097]).unwrap();
        assert!(Vapid::load_or_create(&path).is_err());
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 4097);
    }
}
