//! Durable, authenticated CA rotation links.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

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

#[derive(Debug)]
pub(crate) enum ReadFailure {
    Storage,
    Damaged,
}

pub(crate) enum TrustRead {
    Current(Vec<Vec<u8>>),
    Unavailable(ReadFailure),
}

fn damage_cache() -> &'static Mutex<HashMap<PathBuf, String>> {
    static REPORTED: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();
    REPORTED.get_or_init(Default::default)
}

fn clear_damage(dir: &Path) {
    damage_cache().lock().unwrap_or_else(|error| error.into_inner()).remove(dir);
}

fn report_damage(dir: &Path, raw: &[u8], kind: &str) {
    let mut reported = damage_cache().lock().unwrap_or_else(|error| error.into_inner());
    let metadata = if kind == "oversized" {
        std::fs::metadata(dir.join(FILE)).ok().map(|value| (value.len(), value.modified().ok()))
    } else {
        None
    };
    let fingerprint = format!("{kind}:{}:{metadata:?}", nova_pki::sha384_hex(raw));
    if reported.get(dir) != Some(&fingerprint) {
        reported.insert(dir.to_owned(), fingerprint);
        eprintln!("trust file damaged: {kind}");
    }
}

fn verified_links(
    dir: &Path, key: &PkiKey, bound_ca: &[u8],
) -> Result<(Vec<Link>, bool), ReadFailure> {
    let file = match std::fs::File::open(dir.join(FILE)) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            clear_damage(dir);
            return Ok((Vec::new(), false));
        }
        Err(error) => {
            eprintln!("trust read failed: {:?}", error.kind());
            return Err(ReadFailure::Storage);
        }
    };
    let mut raw = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut raw).map_err(|error| {
        eprintln!("trust read failed: {:?}", error.kind());
        ReadFailure::Storage
    })?;
    if raw.len() as u64 > MAX_BYTES {
        report_damage(dir, &raw, "oversized");
        return Err(ReadFailure::Damaged);
    }
    let Ok(file) = serde_json::from_slice::<TrustFile>(&raw) else {
        report_damage(dir, &raw, "malformed");
        return Err(ReadFailure::Damaged);
    };
    if file.version != 1 || file.links.len() > MAX_LINKS {
        report_damage(dir, &raw, "version or link limit");
        return Err(ReadFailure::Damaged);
    }
    if file.links.is_empty() {
        report_damage(dir, &raw, "empty");
        return Err(ReadFailure::Damaged);
    }
    let sealed = unhex(&file.seal)
        .is_ok_and(|sig| key.verify_message(&seal_message(&file.links), &sig));
    let mut invalid = false;
    let has_links = !file.links.is_empty();
    let links: Vec<Link> = file.links.into_iter().filter(|link| {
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
        report_damage(dir, &raw, "invalid link");
        return Err(ReadFailure::Damaged);
    }
    if !links.iter().any(|link| decode(link).is_some_and(|(from, to, _)| {
        from == bound_ca || (sealed && to == bound_ca)
    })) {
        report_damage(dir, &raw, "unrelated");
        return Err(ReadFailure::Damaged);
    }
    if !sealed && has_links {
        report_damage(dir, &raw, "invalid seal");
    } else {
        clear_damage(dir);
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
    cas.retain(|ca| cert_validity(ca)
        .is_ok_and(|(start, end)| start <= now && now <= end));
    cas
}

/// The bound CA first, then date-valid CAs linked to it by authenticated offers.
pub fn trusted_cas(
    dir: &Path, key: &PkiKey, bound_ca: &[u8], now: i64,
) -> Result<Vec<Vec<u8>>, TrustError> {
    trusted_cas_for_dial(dir, key, bound_ca, now).map_err(|_| TrustError::Storage)
}

pub(crate) fn trusted_cas_for_dial(
    dir: &Path, key: &PkiKey, bound_ca: &[u8], now: i64,
) -> Result<Vec<Vec<u8>>, ReadFailure> {
    let (links, sealed) = verified_links(dir, key, bound_ca)?;
    Ok(reachable(bound_ca, &links, now, sealed))
}

pub(crate) fn read_trust(
    dir: &Path, key: &PkiKey, bound_ca: &[u8], now: i64, running: bool,
) -> TrustRead {
    match verified_links(dir, key, bound_ca) {
        Ok((links, false)) if running && !links.is_empty() => {
            TrustRead::Unavailable(ReadFailure::Damaged)
        }
        Ok((links, sealed)) => TrustRead::Current(reachable(bound_ca, &links, now, sealed)),
        Err(error) => TrustRead::Unavailable(error),
    }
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
    let (mut links, sealed) = match verified_links(dir, key, bound_ca) {
        Ok(result) => result,
        Err(ReadFailure::Damaged) => (Vec::new(), false),
        Err(ReadFailure::Storage) => return Err(TrustError::Storage),
    };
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
    clear_damage(dir);
    Ok(fingerprint)
}
