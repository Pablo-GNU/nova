//! Version 1 sealed backup stream. Callers must discard output on any error.
use std::{fs::File, io::{self, Read, Seek, SeekFrom, Write}, path::Path};
use crate::brain_fs::BrainRoot;
use argon2::{Algorithm, Argon2, Params, Version};
use aws_lc_rs::{digest, hkdf, kem};
use chacha20poly1305::{aead::{Aead, KeyInit, Payload}, ChaCha20Poly1305, Nonce};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const MAGIC: &[u8; 8] = b"NOVABK01";
const CHUNK: usize = 1024 * 1024;
const MAX_HEADER: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum SealError {
    #[error("wrong passphrase")] WrongPassphrase,
    #[error("corrupt backup")] Corrupt,
    #[error("unsupported backup or parameters")] Unsupported,
    #[error("I/O error")] Io,
}
impl From<io::Error> for SealError { fn from(_: io::Error) -> Self { Self::Io } }

#[derive(Clone, Serialize, Deserialize)]
struct KdfParams { memory_kib: u32, iterations: u32, parallelism: u32 }
#[derive(Clone, Serialize, Deserialize)]
pub struct BackupKeys {
    version: u32,
    public_key: Vec<u8>,
    wrapped_key: Vec<u8>,
    salt: [u8; 16],
    nonce: [u8; 12],
    argon2: KdfParams,
}
impl std::fmt::Debug for BackupKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("BackupKeys { .. }") }
}
impl BackupKeys {
    pub fn create(passphrase: &str) -> Result<Self, SealError> {
        Self::create_with(passphrase, KdfParams { memory_kib: 256 * 1024, iterations: 3, parallelism: 1 })
    }
    #[cfg(test)]
    pub(super) fn create_test(passphrase: &str) -> Result<Self, SealError> {
        Self::create_with(passphrase, KdfParams { memory_kib: 32, iterations: 1, parallelism: 1 })
    }
    fn create_with(passphrase: &str, argon2: KdfParams) -> Result<Self, SealError> {
        if !(12..=1024).contains(&passphrase.chars().count()) { return Err(SealError::Unsupported); }
        let private = kem::DecapsulationKey::generate(&kem::ML_KEM_1024).map_err(|_| SealError::Unsupported)?;
        let public = private.encapsulation_key().and_then(|k| k.key_bytes()).map_err(|_| SealError::Unsupported)?;
        let private_bytes = private.key_bytes().map_err(|_| SealError::Unsupported)?;
        let mut salt = [0;16]; let mut nonce = [0;12];
        getrandom::fill(&mut salt).map_err(|_| SealError::Unsupported)?;
        getrandom::fill(&mut nonce).map_err(|_| SealError::Unsupported)?;
        let key = derive(passphrase, &salt, &argon2)?;
        let cipher = ChaCha20Poly1305::new_from_slice(&key[..]).map_err(|_| SealError::Unsupported)?;
        let wrapped_key = cipher.encrypt(Nonce::from_slice(&nonce), private_bytes.as_ref()).map_err(|_| SealError::Unsupported)?;
        Ok(Self { version: 1, public_key: public.as_ref().to_vec(), wrapped_key, salt, nonce, argon2 })
    }
    fn unwrap(&self, passphrase: &str) -> Result<kem::DecapsulationKey, SealError> {
        if self.version != 1 { return Err(SealError::Unsupported); }
        if self.public_key.len() != 1568 || self.wrapped_key.len() != 3184 { return Err(SealError::Corrupt); }
        let key = derive(passphrase, &self.salt, &self.argon2)?;
        let cipher = ChaCha20Poly1305::new_from_slice(&key[..]).map_err(|_| SealError::Corrupt)?;
        let private = Zeroizing::new(cipher.decrypt(Nonce::from_slice(&self.nonce), self.wrapped_key.as_ref()).map_err(|_| SealError::WrongPassphrase)?);
        // ML-KEM-1024 decapsulation keys encode the encapsulation key after the
        // 1536-byte PKE secret. aws-lc cannot export it from imported keys.
        if private.get(1536..3104) != Some(self.public_key.as_slice()) { return Err(SealError::Corrupt); }
        let private = kem::DecapsulationKey::new(&kem::ML_KEM_1024, &private).map_err(|_| SealError::Corrupt)?;
        let public = kem::EncapsulationKey::new(&kem::ML_KEM_1024, &self.public_key).map_err(|_| SealError::Corrupt)?;
        let (ciphertext, expected) = public.encapsulate().map_err(|_| SealError::Corrupt)?;
        let actual = private.decapsulate(kem::Ciphertext::from(ciphertext.as_ref())).map_err(|_| SealError::Corrupt)?;
        if !bool::from(subtle::ConstantTimeEq::ct_eq(expected.as_ref(), actual.as_ref())) { return Err(SealError::Corrupt); }
        Ok(private)
    }
    pub fn save(&self, path: &Path) -> Result<(), SealError> {
        let data = serde_json::to_vec(self).map_err(|_| SealError::Corrupt)?;
        let checksum = digest::digest(&digest::SHA512, &data);
        let envelope = KeyFile { data, checksum: checksum.as_ref().to_vec() };
        let bytes = serde_json::to_vec(&envelope).map_err(|_| SealError::Corrupt)?;
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let name = path.file_name().ok_or(SealError::Io)?;
        BrainRoot::open(parent)?.write_atomic(Path::new(name), &bytes, 0o600)?;
        Ok(())
    }
    pub fn load(path: &Path) -> Result<Self, SealError> {
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let name = path.file_name().ok_or(SealError::Io)?;
        let bytes = BrainRoot::open(parent)?.read(Path::new(name), 256 * 1024).map_err(|e| if e.kind() == io::ErrorKind::InvalidData { SealError::Corrupt } else { SealError::Io })?;
        let envelope: KeyFile = serde_json::from_slice(&bytes).map_err(|_| SealError::Corrupt)?;
        if digest::digest(&digest::SHA512, &envelope.data).as_ref() != envelope.checksum { return Err(SealError::Corrupt); }
        let keys: Self = serde_json::from_slice(&envelope.data).map_err(|_| SealError::Corrupt)?;
        if keys.version != 1 { return Err(SealError::Unsupported); }
        if keys.public_key.len() != 1568 || keys.wrapped_key.len() != 3184 { return Err(SealError::Corrupt); }
        Ok(keys)
    }
    pub fn verify_passphrase(&self, passphrase: &str) -> bool { self.unwrap(passphrase).is_ok() }
}
#[derive(Serialize, Deserialize)]
struct KeyFile { data: Vec<u8>, checksum: Vec<u8> }
fn derive(passphrase: &str, salt: &[u8;16], p: &KdfParams) -> Result<Zeroizing<[u8;32]>, SealError> {
    if p.memory_kib > 1024*1024 || p.iterations > 10 || p.parallelism > 4 { return Err(SealError::Unsupported); }
    let params = Params::new(p.memory_kib, p.iterations, p.parallelism, Some(32)).map_err(|_| SealError::Unsupported)?;
    let mut key = Zeroizing::new([0;32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params).hash_password_into(passphrase.as_bytes(), salt, &mut *key).map_err(|_| SealError::Unsupported)?;
    Ok(key)
}
#[derive(Serialize, Deserialize)]
struct Header { keys: BackupKeys, ciphertext: Vec<u8> }
struct KeyLen;
impl hkdf::KeyType for KeyLen { fn len(&self) -> usize { 32 } }
fn data_key(secret: &[u8], header: &[u8]) -> Result<Zeroizing<[u8;32]>, SealError> {
    let hash = digest::digest(&digest::SHA512, header);
    let salt = hkdf::Salt::none(hkdf::HKDF_SHA512);
    let prk = salt.extract(secret);
    let mut key = Zeroizing::new([0;32]);
    prk.expand(&[hash.as_ref()], KeyLen).map_err(|_| SealError::Corrupt)?.fill(&mut *key).map_err(|_| SealError::Corrupt)?;
    Ok(key)
}
fn nonce(counter: u64, final_chunk: bool) -> [u8;12] {
    let mut result = [0;12]; result[..8].copy_from_slice(&counter.to_be_bytes()); result[8] = u8::from(final_chunk); result
}
fn read_full_or_eof(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() { match r.read(&mut buf[n..]) { Ok(0) => break, Ok(k) => n += k, Err(e) if e.kind() == io::ErrorKind::Interrupted => (), Err(e) => return Err(e) } }
    Ok(n)
}
fn exact(r: &mut impl Read, buf: &mut [u8]) -> Result<(), SealError> {
    if read_full_or_eof(r, buf)? != buf.len() { return Err(SealError::Corrupt); } Ok(())
}
/// Writes a stream of authenticated chunks and returns the plaintext byte count.
pub fn seal(keys: &BackupKeys, reader: impl Read, writer: impl Write) -> Result<u64, SealError> {
    Ok(seal_inner(keys, reader, writer)?.0.bytes)
}
#[derive(Debug)]
pub struct Sealed { pub bytes: u64, pub sha256: [u8; 32] }
fn seal_inner(keys: &BackupKeys, mut reader: impl Read, mut writer: impl Write) -> Result<(Sealed, Zeroizing<[u8; 32]>, Vec<u8>), SealError> {
    if keys.version != 1 { return Err(SealError::Unsupported); }
    let public = kem::EncapsulationKey::new(&kem::ML_KEM_1024, &keys.public_key).map_err(|_| SealError::Corrupt)?;
    let (ciphertext, secret) = public.encapsulate().map_err(|_| SealError::Unsupported)?;
    let json = serde_json::to_vec(&Header { keys: keys.clone(), ciphertext: ciphertext.as_ref().to_vec() }).map_err(|_| SealError::Corrupt)?;
    // The limit covers magic, length, JSON, and its corruption checksum.
    if json.len() + 76 > MAX_HEADER { return Err(SealError::Unsupported); }
    let mut header = Vec::with_capacity(json.len()+76);
    header.extend_from_slice(MAGIC); header.extend_from_slice(&(json.len() as u32).to_be_bytes()); header.extend_from_slice(&json);
    let checksum = digest::digest(&digest::SHA512, &header); header.extend_from_slice(checksum.as_ref());
    let key = data_key(secret.as_ref(), &header)?;
    let cipher = ChaCha20Poly1305::new_from_slice(&key[..]).map_err(|_| SealError::Unsupported)?;
    writer.write_all(&header)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buf = Zeroizing::new(vec![0;CHUNK]); let mut counter = 0u64; let mut total = 0u64;
    loop {
        let n = read_full_or_eof(&mut reader, &mut buf)?;
        // A full chunk is non-final; exact multiples have an empty final chunk.
        let final_chunk = n < CHUNK;
        hash.update(&buf[..n]);
        let n32 = n as u32;
        let mut record = n32.to_be_bytes(); if final_chunk { record[0] |= 0x80; }
        let nonce_bytes = nonce(counter, final_chunk);
        let encrypted = cipher.encrypt(Nonce::from_slice(&nonce_bytes), Payload { msg: &buf[..n], aad: &record }).map_err(|_| SealError::Unsupported)?;
        writer.write_all(&record)?; writer.write_all(&encrypted)?;
        total = total.checked_add(n as u64).ok_or(SealError::Unsupported)?;
        if final_chunk {
            writer.flush()?;
            let mut sha256 = [0; 32]; sha256.copy_from_slice(hash.finish().as_ref());
            return Ok((Sealed { bytes: total, sha256 }, key, header));
        }
        counter = counter.checked_add(1).ok_or(SealError::Unsupported)?;
    }
}
/// Write, sync, and authenticate the complete file using the in-memory data key.
pub fn seal_verified(keys: &BackupKeys, reader: impl Read, file: &mut File) -> Result<Sealed, SealError> {
    seal_verified_inner(keys, reader, file, |_| Ok(()))
}
fn seal_verified_inner(keys: &BackupKeys, reader: impl Read, file: &mut File, after_sync: impl FnOnce(&mut File) -> io::Result<()>) -> Result<Sealed, SealError> {
    file.seek(SeekFrom::Start(0))?; file.set_len(0)?;
    let (sealed, key, header) = seal_inner(keys, reader, &mut *file)?;
    file.sync_all()?;
    after_sync(file)?;
    file.seek(SeekFrom::Start(0))?;
    let mut actual = vec![0; header.len()]; exact(file, &mut actual)?;
    if actual != header { return Err(SealError::Corrupt); }
    let mut hash = HashWriter(digest::Context::new(&digest::SHA256));
    let count = decrypt_chunks(file, &mut hash, &key)?;
    if count != sealed.bytes || hash.0.finish().as_ref() != sealed.sha256 { return Err(SealError::Corrupt); }
    Ok(sealed)
}
struct HashWriter(digest::Context);
impl Write for HashWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> { self.0.update(data); Ok(data.len()) }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}
/// On error the writer may contain an authenticated prefix, not a complete archive.
pub fn open(passphrase: &str, mut reader: impl Read, mut writer: impl Write) -> Result<u64, SealError> {
    let mut prefix = [0;12]; exact(&mut reader, &mut prefix)?;
    if &prefix[..8] != MAGIC { return Err(SealError::Corrupt); }
    let len = u32::from_be_bytes(prefix[8..].try_into().unwrap()) as usize;
    if len > MAX_HEADER - 76 { return Err(SealError::Corrupt); }
    let mut header = Vec::with_capacity(len+76); header.extend_from_slice(&prefix); header.resize(12+len, 0); exact(&mut reader, &mut header[12..])?;
    let checksum = digest::digest(&digest::SHA512, &header); let mut given = [0;64]; exact(&mut reader, &mut given)?;
    if checksum.as_ref() != given { return Err(SealError::Corrupt); }
    let parsed: Header = serde_json::from_slice(&header[12..]).map_err(|_| SealError::Corrupt)?;
    header.extend_from_slice(&given);
    let private = parsed.keys.unwrap(passphrase)?;
    let secret = private.decapsulate(kem::Ciphertext::from(parsed.ciphertext.as_slice())).map_err(|_| SealError::Corrupt)?;
    let key = data_key(secret.as_ref(), &header)?;
    let bytes = decrypt_chunks(&mut reader, &mut writer, &key)?;
    writer.flush()?;
    Ok(bytes)
}
fn decrypt_chunks(mut reader: impl Read, mut writer: impl Write, key: &[u8; 32]) -> Result<u64, SealError> {
    let cipher = ChaCha20Poly1305::new_from_slice(&key[..]).map_err(|_| SealError::Corrupt)?;
    let mut counter = 0u64; let mut total = 0u64;
    loop {
        let mut record = [0;4]; exact(&mut reader, &mut record)?;
        let value = u32::from_be_bytes(record); let final_chunk = value & 0x80000000 != 0; let n = (value & 0x7fffffff) as usize;
        if n > CHUNK || (!final_chunk && n != CHUNK) || (final_chunk && n == CHUNK) { return Err(SealError::Corrupt); }
        let mut encrypted = vec![0;n+16]; exact(&mut reader, &mut encrypted)?;
        let nonce_bytes = nonce(counter, final_chunk);
        let plaintext = Zeroizing::new(cipher.decrypt(Nonce::from_slice(&nonce_bytes), Payload { msg: &encrypted, aad: &record }).map_err(|_| SealError::Corrupt)?);
        if final_chunk { let mut trailing = [0;1]; if read_full_or_eof(&mut reader, &mut trailing)? != 0 { return Err(SealError::Corrupt); } }
        writer.write_all(&plaintext)?;
        total = total.checked_add(n as u64).ok_or(SealError::Corrupt)?;
        if final_chunk { return Ok(total); }
        counter = counter.checked_add(1).ok_or(SealError::Corrupt)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const PASS: &str = "correct horse battery staple";
    #[test]
    fn backup_flush_errors_are_reported() {
        struct BadFlush(Vec<u8>);
        impl Write for BadFlush {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> { self.0.extend_from_slice(data); Ok(data.len()) }
            fn flush(&mut self) -> io::Result<()> { Err(io::Error::other("flush failed")) }
        }
        let keys = BackupKeys::create_test(PASS).unwrap();
        assert!(matches!(seal(&keys, &b"data"[..], BadFlush(Vec::new())), Err(SealError::Io)));
        let mut archive = Vec::new(); seal(&keys, &b"data"[..], &mut archive).unwrap();
        assert!(matches!(open(PASS, &archive[..], BadFlush(Vec::new())), Err(SealError::Io)));
    }
    #[test]
    fn backup_key_file_and_verified_readback() {
        use std::{fs::OpenOptions, io::{Seek, SeekFrom, Write}};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys");
        let keys = BackupKeys::create_test(PASS).unwrap();
        keys.save(&path).unwrap();
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(BackupKeys::load(&path).unwrap().verify_passphrase(PASS));
        let mut envelope: KeyFile = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        envelope.checksum[0] ^= 1;
        std::fs::write(&path, serde_json::to_vec(&envelope).unwrap()).unwrap();
        assert!(matches!(BackupKeys::load(&path), Err(SealError::Corrupt)));
        #[cfg(unix)] {
            use std::os::unix::fs::symlink;
            keys.save(&path).unwrap();
            let link = dir.path().join("link"); symlink(&path, &link).unwrap();
            assert!(BackupKeys::load(&link).is_err());
        }
        let mut future = keys.clone(); future.version = 2; future.save(&path).unwrap();
        assert!(matches!(BackupKeys::load(&path), Err(SealError::Unsupported)));
        let mut file = OpenOptions::new().read(true).write(true).create_new(true).open(dir.path().join("archive")).unwrap();
        let result = seal_verified(&keys, &b"payload"[..], &mut file).unwrap();
        assert_eq!(result.bytes, 7);
        assert_eq!(result.sha256.as_slice(), digest::digest(&digest::SHA256, b"payload").as_ref());
        file.seek(SeekFrom::Start(0)).unwrap();
        let mut plain = Vec::new(); open(PASS, &mut file, &mut plain).unwrap(); assert_eq!(plain, b"payload");
        file.set_len(0).unwrap(); file.seek(SeekFrom::Start(0)).unwrap();
        assert!(matches!(seal_verified_inner(&keys, &b"payload"[..], &mut file, |f| {
            f.seek(SeekFrom::End(-1))?; let mut byte = [0]; f.read_exact(&mut byte)?; byte[0] ^= 1;
            f.seek(SeekFrom::End(-1))?; f.write_all(&byte)?; Ok(())
        }), Err(SealError::Corrupt)));
    }
    #[test]
    fn backup_corrupt_private_key_is_rejected() {
        let mut keys = BackupKeys::create_test(PASS).unwrap();
        let key = derive(PASS, &keys.salt, &keys.argon2).unwrap();
        let cipher = ChaCha20Poly1305::new_from_slice(&key[..]).unwrap();
        let mut private = Zeroizing::new(cipher.decrypt(Nonce::from_slice(&keys.nonce), keys.wrapped_key.as_ref()).unwrap());
        private[0] ^= 1;
        keys.wrapped_key = cipher.encrypt(Nonce::from_slice(&keys.nonce), private.as_ref()).unwrap();
        assert!(!keys.verify_passphrase(PASS));
    }
    #[test]
    fn backup_mismatched_public_key_is_rejected() {
        let mut keys = BackupKeys::create_test(PASS).unwrap();
        keys.public_key = BackupKeys::create_test(PASS).unwrap().public_key;
        assert!(!keys.verify_passphrase(PASS));
        let mut archive = Vec::new();
        seal(&keys, &b"data"[..], &mut archive).unwrap();
        assert!(matches!(open(PASS, &archive[..], Vec::new()), Err(SealError::Corrupt)));
    }
    #[test]
    fn backup_real_parameters_and_boundaries() {
        let keys = BackupKeys::create(PASS).unwrap();
        assert_eq!((keys.argon2.memory_kib, keys.argon2.iterations, keys.argon2.parallelism), (262144, 3, 1));
        assert!(keys.verify_passphrase(PASS));
        assert!(BackupKeys::create_test(&"é".repeat(11)).is_err());
        assert!(BackupKeys::create_test(&"é".repeat(12)).is_ok());
        assert!(BackupKeys::create_test(&"é".repeat(1024)).is_ok());
        assert!(BackupKeys::create_test(&"é".repeat(1025)).is_err());
        assert!(!format!("{keys:?}").contains(PASS));
        for e in [SealError::WrongPassphrase, SealError::Corrupt, SealError::Unsupported, SealError::Io] {
            assert!(!format!("{e:?} {e}").contains(PASS));
        }
    }
    #[test]
    fn backup_rejects_malformed_records() {
        let keys = BackupKeys::create_test(PASS).unwrap();
        let mut archive = Vec::new(); seal(&keys, &vec![7; 2*CHUNK+1][..], &mut archive).unwrap();
        let len = u32::from_be_bytes(archive[8..12].try_into().unwrap()) as usize;
        let start = 12 + len + 64;
        let marker = b"\"wrapped_key\":[";
        let wrapped_offset = archive.windows(marker.len()).position(|w| w == marker).unwrap() + marker.len();
        for offset in [12, wrapped_offset, start+4, start+4+CHUNK, start+4+CHUNK+16+4, start+2*(4+CHUNK+16)-1, start+2*(4+CHUNK+16)+4, archive.len()-1] {
            let mut bad = archive.clone(); bad[offset] ^= 1;
            assert!(matches!(open(PASS, &bad[..], Vec::new()), Err(SealError::Corrupt)), "offset {offset}");
        }
        let mut truncated = archive.clone(); truncated.truncate(start+2*(4+CHUNK+16));
        assert!(matches!(open(PASS, &truncated[..], Vec::new()), Err(SealError::Corrupt)));
        let size = 4+CHUNK+16; let mut swapped = archive.clone();
        swapped[start..start+size].copy_from_slice(&archive[start+size..start+2*size]);
        swapped[start+size..start+2*size].copy_from_slice(&archive[start..start+size]);
        assert!(matches!(open(PASS, &swapped[..], Vec::new()), Err(SealError::Corrupt)));
        let mut oversized = archive.clone(); oversized[8..12].copy_from_slice(&(65536u32).to_be_bytes());
        assert!(matches!(open(PASS, &oversized[..], Vec::new()), Err(SealError::Corrupt)));
        for params in [KdfParams { memory_kib: 1048577, iterations: 1, parallelism: 1 }, KdfParams { memory_kib: 32, iterations: 11, parallelism: 1 }, KdfParams { memory_kib: 32, iterations: 1, parallelism: 5 }] {
            let mut hostile = keys.clone(); hostile.argon2 = params;
            let mut bad = Vec::new(); seal(&hostile, &b"x"[..], &mut bad).unwrap();
            assert!(matches!(open(PASS, &bad[..], Vec::new()), Err(SealError::Unsupported)));
        }
        let mut damaged_keys = keys.clone(); damaged_keys.wrapped_key[0] ^= 1;
        let mut bad = Vec::new(); seal(&damaged_keys, &b"x"[..], &mut bad).unwrap();
        // Wrapping authentication alone cannot distinguish this case from a wrong passphrase.
        assert!(matches!(open(PASS, &bad[..], Vec::new()), Err(SealError::WrongPassphrase)));
    }
    #[test]
    fn backup_roundtrips_and_detects_damage() {
        let keys = BackupKeys::create_test(PASS).unwrap();
        assert!(keys.verify_passphrase(PASS)); assert!(!keys.verify_passphrase("wrong passphrase"));
        let json = serde_json::to_string(&keys).unwrap(); let keys: BackupKeys = serde_json::from_str(&json).unwrap();
        for size in [0, 1, 1<<20, (1<<20)+1, 5*(1<<20)+17] {
            let input = vec![42; size]; let mut archive = Vec::new();
            assert_eq!(seal(&keys, &input[..], &mut archive).unwrap(), size as u64);
            let mut out = Vec::new(); assert_eq!(open(PASS, &archive[..], &mut out).unwrap(), size as u64); assert_eq!(input, out);
            assert!(matches!(open("wrong passphrase", &archive[..], Vec::new()), Err(SealError::WrongPassphrase)));
            let mut damaged = archive.clone(); damaged[0] ^= 1; assert!(matches!(open(PASS, &damaged[..], Vec::new()), Err(SealError::Corrupt)));
            let mut damaged = archive.clone(); *damaged.last_mut().unwrap() ^= 1; assert!(matches!(open(PASS, &damaged[..], Vec::new()), Err(SealError::Corrupt)));
            let mut damaged = archive.clone(); damaged.push(0); assert!(matches!(open(PASS, &damaged[..], Vec::new()), Err(SealError::Corrupt)));
            let mut another = Vec::new(); seal(&keys, &input[..], &mut another).unwrap(); assert_ne!(archive, another);
        }
    }
}
