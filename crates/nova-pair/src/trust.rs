//! Durable, authenticated CA rotation links.

use std::io::Read;
use std::path::Path;

use nova_pki::{cert_validity, verify_offer, PkiKey, TrustOffer};
use serde::{Deserialize, Serialize};

use crate::wire::{hex, unhex};

const FILE: &str = "trust.json";
const MAX_BYTES: u64 = 256 * 1024;
const MAX_LINKS: usize = 4;

#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    #[error("invalid trust offer")]
    Invalid,
    #[error("trust storage error")]
    Storage,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    from: String,
    to: String,
    signature: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustFile {
    version: u32,
    links: Vec<Link>,
    #[serde(default)]
    seal: String,
}

fn seal_message(links: &[Link]) -> Vec<u8> {
    let bytes = serde_json::to_vec(links).expect("serialize links");
    let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA384, &bytes);
    [b"nova trust store v1".as_slice(), hash.as_ref()].concat()
}

fn decode(link: &Link) -> Option<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    Some((unhex(&link.from).ok()?, unhex(&link.to).ok()?, unhex(&link.signature).ok()?))
}

fn verified_links(dir: &Path, key: &PkiKey) -> Result<(Vec<Link>, bool), TrustError> {
    let file = match std::fs::File::open(dir.join(FILE)) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), false)),
        Err(error) => {
            eprintln!("trust read failed: {:?}", error.kind());
            return Err(TrustError::Storage);
        }
    };
    let mut raw = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut raw).map_err(|error| {
        eprintln!("trust read failed: {:?}", error.kind());
        TrustError::Storage
    })?;
    if raw.len() as u64 > MAX_BYTES {
        eprintln!("trust read failed: oversized");
        return Err(TrustError::Storage);
    }
    let Ok(file) = serde_json::from_slice::<TrustFile>(&raw) else {
        eprintln!("ignoring invalid trust.json");
        return Ok((Vec::new(), false));
    };
    if file.version != 1 || file.links.len() > MAX_LINKS {
        eprintln!("ignoring invalid trust.json");
        return Ok((Vec::new(), false));
    }
    let sealed = unhex(&file.seal)
        .is_ok_and(|sig| key.verify_message(&seal_message(&file.links), &sig));
    if !sealed {
        eprintln!("ignoring invalid trust.json seal");
    }
    let mut invalid = false;
    let links = file.links.into_iter().filter(|link| {
        let valid = (|| {
            let (from, to, signature) = decode(link)?;
            let start = cert_validity(&from).ok()?.0.max(cert_validity(&to).ok()?.0);
            let time = start.checked_add(1)?;
            verify_offer(&from, &TrustOffer { next_ca: to, signature }, time).ok()?;
            Some(())
        })().is_some();
        invalid |= !valid;
        valid
    }).collect();
    if invalid {
        eprintln!("ignoring invalid trust.json links");
    }
    Ok((links, sealed))
}

fn reachable(bound_ca: &[u8], links: &[Link], now: i64, reverse: bool) -> Vec<Vec<u8>> {
    let mut cas = vec![bound_ca.to_vec()];
    loop {
        let before = cas.len();
        for link in links {
            let Some((from, to, _)) = decode(link) else {
                continue;
            };
            if cas.contains(&from) && !cas.contains(&to) {
                cas.push(to.clone());
            }
            if reverse && cas.contains(&to) && !cas.contains(&from) {
                cas.push(from);
            }
        }
        if cas.len() == before {
            break;
        }
    }
    cas.retain(|ca| ca == bound_ca || cert_validity(ca)
        .is_ok_and(|(start, end)| start <= now && now <= end));
    cas
}

/// The bound CA first, then date-valid CAs linked to it by authenticated offers.
pub fn trusted_cas(
    dir: &Path, key: &PkiKey, bound_ca: &[u8], now: i64,
) -> Result<Vec<Vec<u8>>, TrustError> {
    let (links, sealed) = verified_links(dir, key)?;
    Ok(reachable(bound_ca, &links, now, sealed))
}

/// Authenticate and atomically persist a successor offer.
pub fn accept_trust_offer(
    dir: &Path,
    key: &PkiKey,
    bound_ca: &[u8],
    next_ca: &[u8],
    signature: &[u8],
    now: i64,
) -> Result<String, TrustError> {
    let lock = crate::client::lock_dir(dir).map_err(|error| {
        let kind = match error {
            crate::PairError::Io(error) => format!("{:?}", error.kind()),
            _ => "state".into(),
        };
        eprintln!("trust storage failed: {kind}");
        TrustError::Storage
    })?;
    let _gate = crate::client::gate(&lock);
    let (mut links, sealed) = verified_links(dir, key)?;
    let trusted = reachable(bound_ca, &links, now, sealed);
    if !sealed {
        links.retain(|link| decode(link).is_some_and(|(from, to, _)| {
            trusted.contains(&from) && trusted.contains(&to)
        }));
    }
    let offer = TrustOffer { next_ca: next_ca.to_vec(), signature: signature.to_vec() };
    let signer = trusted.iter().find(|ca| verify_offer(ca, &offer, now).is_ok())
        .ok_or(TrustError::Invalid)?;
    let fingerprint = nova_pki::sha384_hex(next_ca);
    if sealed && trusted.iter().any(|ca| ca == next_ca) {
        return Ok(fingerprint);
    }
    links.retain(|link| {
        decode(link).is_some_and(|(from, to, _)| {
            let from_expired = cert_validity(&from).is_ok_and(|(_, end)| end < now);
            let to_expired = cert_validity(&to).is_ok_and(|(_, end)| end < now);
            !(from_expired && to_expired)
        })
    });
    if !trusted.iter().any(|ca| ca == next_ca) {
        if links.len() >= MAX_LINKS {
            eprintln!("trust storage failed: too many links");
            return Err(TrustError::Storage);
        }
        links.push(Link { from: hex(signer), to: hex(next_ca), signature: hex(signature) });
    }
    let seal = key.sign_message(&seal_message(&links)).map_err(|_| {
        eprintln!("trust storage failed: signing");
        TrustError::Storage
    })?;
    let raw = serde_json::to_vec(&TrustFile { version: 1, links, seal: hex(&seal) })
        .map_err(|_| {
            eprintln!("trust storage failed: serialization");
            TrustError::Storage
        })?;
    if raw.len() as u64 > MAX_BYTES {
        eprintln!("trust storage failed: oversized");
        return Err(TrustError::Storage);
    }
    nova_pki::write_secret(&dir.join(FILE), &raw).map_err(|error| {
        match error {
            nova_pki::Error::Io(error) => eprintln!("trust storage failed: {:?}", error.kind()),
            _ => eprintln!("trust storage failed: key or certificate"),
        }
        TrustError::Storage
    })?;
    Ok(fingerprint)
}
