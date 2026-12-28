//! Web Push message encryption (RFC 8291, aes128gcm of RFC 8188).
use aws_lc_rs::{aead, agreement, hkdf, rand};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::SecureRandom;

pub(crate) mod notify;
mod send;
mod store;
pub(crate) mod supervisor;
mod vapid;
pub use send::{deliver, send, Connector, SendError, Sent};
pub use store::{PushStore, StoredSubscription};
pub use vapid::{classify, request, Outcome, Request, Subscription, Urgency, Vapid, VapidError};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SubscribeError { Invalid, Unavailable }

pub(crate) fn unavailable(kind: &'static str) -> SubscribeError {
    use std::sync::atomic::{AtomicBool, Ordering};
    static KEY: AtomicBool = AtomicBool::new(false);
    static LOCK: AtomicBool = AtomicBool::new(false);
    static STORE: AtomicBool = AtomicBool::new(false);
    let logged = match kind { "key" => &KEY, "lock" => &LOCK, _ => &STORE };
    if !logged.swap(true, Ordering::Relaxed) { eprintln!("webpush: {kind} unavailable"); }
    SubscribeError::Unavailable
}

pub(crate) fn subscribe(shared: &crate::daemon::serve::Shared, state_dir: &std::path::Path,
    node_id: &str, json: &serde_json::Value, now: i64) -> Result<(), SubscribeError> {
    Subscription::parse(json).map_err(|_| SubscribeError::Invalid)?;
    let key = supervisor::public_key(state_dir).map_err(|_| unavailable("key"))?;
    let guard = shared.lock().map_err(|_| unavailable("lock"))?;
    PushStore::new(&guard.0, state_dir).set(node_id, json, &key, now)
        .map_err(|_| unavailable("store"))
}

pub(crate) fn unsubscribe(shared: &crate::daemon::serve::Shared, node_id: &str)
    -> Result<(), SubscribeError> {
    let guard = shared.lock().map_err(|_| unavailable("lock"))?;
    let rows = guard.0.push_subscriptions().map_err(|_| unavailable("store"))?;
    if let Some((_, sealed, _)) = rows.into_iter().find(|(id, _, _)| id == node_id) {
        if guard.0.delete_push_subscription(node_id, &sealed)
            .map_err(|_| unavailable("store"))? {
            supervisor::Bell::ring_all();
        }
    }
    Ok(())
}

/// Receiver keys of a subscription.
pub struct Receiver {
    public: [u8; 65],
    auth: [u8; 16],
}

impl std::fmt::Debug for Receiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Receiver { .. }")
    }
}

impl Receiver {
    pub fn new(p256dh: &str, auth: &str) -> Result<Self, Error> {
        let public: [u8; 65] = URL_SAFE_NO_PAD.decode(p256dh).map_err(|_| Error::InvalidKey)?
            .try_into().map_err(|_| Error::InvalidKey)?;
        let auth: [u8; 16] = URL_SAFE_NO_PAD.decode(auth).map_err(|_| Error::InvalidKey)?
            .try_into().map_err(|_| Error::InvalidKey)?;
        if public[0] != 4 {
            return Err(Error::InvalidKey);
        }
        let unparsed = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &public);
        let _: agreement::ParsedPublicKey = unparsed.try_into().map_err(|_| Error::InvalidKey)?;
        Ok(Self { public, auth })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error { InvalidKey, TooLong, Crypto, InvalidEndpoint, InvalidSubscription }

struct Length(usize);
impl hkdf::KeyType for Length {
    fn len(&self) -> usize { self.0 }
}

fn expand(prk: &hkdf::Prk, info: &[u8], out: &mut [u8]) -> Result<(), Error> {
    let parts = [info];
    prk.expand(&parts, Length(out.len())).map_err(|_| Error::Crypto)?
        .fill(out).map_err(|_| Error::Crypto)
}

fn keys(to: &Receiver, salt: &[u8; 16], sender_public: &[u8], shared: &[u8])
    -> Result<([u8; 16], [u8; 12]), Error>
{
    let mut info = b"WebPush: info\0".to_vec();
    info.extend_from_slice(&to.public);
    info.extend_from_slice(sender_public);
    let mut ikm = [0; 32];
    expand(&hkdf::Salt::new(hkdf::HKDF_SHA256, &to.auth).extract(shared), &info, &mut ikm)?;
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(&ikm);
    let mut key = [0; 16];
    let mut nonce = [0; 12];
    expand(&prk, b"Content-Encoding: aes128gcm\0", &mut key)?;
    expand(&prk, b"Content-Encoding: nonce\0", &mut nonce)?;
    Ok((key, nonce))
}

/// Encrypt a single record, padding the plaintext and delimiter to a multiple of 256 bytes.
pub fn encrypt(plain: &[u8], to: &Receiver) -> Result<Vec<u8>, Error> {
    if plain.len() > 3000 { return Err(Error::TooLong); }
    let rng = rand::SystemRandom::new();
    let mut salt = [0; 16];
    rng.fill(&mut salt).map_err(|_| Error::Crypto)?;
    let private = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
        .map_err(|_| Error::Crypto)?;
    let public = private.compute_public_key().map_err(|_| Error::Crypto)?;
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &to.public);
    let pad = (256 - (plain.len() + 1) % 256) % 256;
    agreement::agree_ephemeral(private, &peer, Error::Crypto, |shared| {
        seal(plain, pad, to, salt, public.as_ref(), shared)
    })
}

fn seal(plain: &[u8], pad: usize, to: &Receiver, salt: [u8; 16], sender_public: &[u8],
    shared: &[u8]) -> Result<Vec<u8>, Error>
{
    let (key, nonce) = keys(to, &salt, sender_public, shared)?;
    let key = aead::UnboundKey::new(&aead::AES_128_GCM, &key).map_err(|_| Error::Crypto)?;
    let key = aead::LessSafeKey::new(key);
    let mut ciphertext = plain.to_vec();
    ciphertext.push(2);
    ciphertext.resize(ciphertext.len() + pad, 0);
    key.seal_in_place_append_tag(aead::Nonce::assume_unique_for_key(nonce), aead::Aad::empty(),
        &mut ciphertext).map_err(|_| Error::Crypto)?;
    let mut body = Vec::with_capacity(86 + ciphertext.len());
    body.extend_from_slice(&salt);
    body.extend_from_slice(&4096u32.to_be_bytes());
    body.push(65);
    body.extend_from_slice(sender_public);
    body.extend_from_slice(&ciphertext);
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(value: &str) -> Vec<u8> { URL_SAFE_NO_PAD.decode(value).unwrap() }
    fn encode(value: &[u8]) -> String { URL_SAFE_NO_PAD.encode(value) }

    #[test]
    fn rfc_8291_vector() {
        let receiver = Receiver::new(
            concat!("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8p",
                "ZGH6SRpkNtoIAiw4"),
            "BTBZMqHH6r4Tts7J_aSIgg").unwrap();
        let salt = decode("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let sender = decode(concat!("BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIg",
            "Dll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8"));
        let shared = decode("kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs");
        let expected = decode(concat!(
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIg",
            "Dll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks",
            "3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"));
        assert_eq!(seal(b"When I grow up, I want to be a watermelon", 0, &receiver,
            salt, &sender, &shared).unwrap(), expected);
    }

    #[test]
    fn round_trip_and_padding() {
        let private = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let public = private.compute_public_key().unwrap();
        let receiver = Receiver::new(&encode(public.as_ref()), &encode(&[7; 16])).unwrap();
        let first = encrypt(b"hello", &receiver).unwrap();
        let second = encrypt(b"hello", &receiver).unwrap();
        assert_ne!(first, second);
        for body in [&first, &second] {
            assert_eq!(&body[16..21], &[0, 0, 16, 0, 65]);
            let salt: [u8; 16] = body[..16].try_into().unwrap();
            let sender = &body[21..86];
            let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, sender);
            agreement::agree(&private, &peer, Error::Crypto, |shared| {
                let (key, nonce) = keys(&receiver, &salt, sender, shared)?;
                let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM,
                    &key).map_err(|_| Error::Crypto)?);
                let mut ciphertext = body[86..].to_vec();
                let decoded = key.open_in_place(aead::Nonce::assume_unique_for_key(nonce),
                    aead::Aad::empty(), &mut ciphertext).map_err(|_| Error::Crypto)?;
                assert_eq!(&decoded[..6], b"hello\x02");
                assert!(decoded[6..].iter().all(|b| *b == 0));
                Ok(())
            }).unwrap();
        }
        assert_eq!(encrypt(&[0; 10], &receiver).unwrap().len(),
            encrypt(&[0; 200], &receiver).unwrap().len());
    }

    #[test]
    fn rejects_invalid_and_redacts_debug() {
        let private = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let public = private.compute_public_key().unwrap();
        let p = encode(public.as_ref());
        let auth = encode(&[7; 16]);
        assert_eq!(Receiver::new("!", &auth).unwrap_err(), Error::InvalidKey);
        assert_eq!(Receiver::new(&encode(&[4; 64]), &auth).unwrap_err(), Error::InvalidKey);
        let mut bad = [0; 65]; bad[0] = 4;
        assert_eq!(Receiver::new(&encode(&bad), &auth).unwrap_err(), Error::InvalidKey);
        assert_eq!(Receiver::new(&p, &encode(&[7; 15])).unwrap_err(), Error::InvalidKey);
        let receiver = Receiver::new(&p, &auth).unwrap();
        assert_eq!(encrypt(&[0; 3001], &receiver).unwrap_err(), Error::TooLong);
        let debug = format!("{receiver:?}");
        assert_eq!(debug, "Receiver { .. }");
        assert!(!debug.contains(&p));
        assert!(!debug.contains(&auth));
    }
}
