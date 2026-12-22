use base64::{engine::general_purpose::STANDARD, Engine};
use nova_proto::{ErrorCode, FileAccept, FileAck, FileReject, FileResult, Message};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use sha2::{Digest, Sha256};
use std::{fs::{self, OpenOptions}, io::{self, Read, Seek, SeekFrom, Write}, path::{Path, PathBuf}, time::{Duration, SystemTime}};

pub(crate) fn default_dir(home: &Path, windows: bool) -> PathBuf {
    if windows { home.join("Documents").join("Nova").join("Recibidos") } else { home.join("Nova").join("Recibidos") }
}

pub(crate) fn resolve_target(requested: Option<&str>, name: &str, default_dir: &Path) -> Result<PathBuf, String> {
    if !nova_proto::valid_file_name(name) { return Err("invalid file name".into()); }
    match requested {
        None => Ok(default_dir.join(name)),
        Some(path) if nova_proto::valid_file_path(path) => {
            let target = Path::new(path);
            if path.ends_with(['/', '\\']) || target.is_dir() { Ok(target.join(name)) } else { Ok(target.to_path_buf()) }
        }
        Some(_) => Err("invalid file path".into()),
    }
}

pub(crate) fn unique(target: &Path) -> PathBuf {
    if !target.exists() && fs::symlink_metadata(target).is_err() { return target.to_path_buf(); }
    let stem = target.file_stem().unwrap_or_default().to_string_lossy();
    let ext = target.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    for i in 1u64.. {
        let candidate = target.with_file_name(format!("{stem} ({i}){ext}"));
        if fs::symlink_metadata(&candidate).is_err() { return candidate; }
    }
    unreachable!()
}

fn suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string(); name.push(suffix); PathBuf::from(name)
}

fn write_sidecar(side: &Path, meta: &Metadata) -> io::Result<()> {
    let tmp = suffix(side, ".tmp");
    fs::write(&tmp, serde_json::to_vec(meta).map_err(io::Error::other)?)?;
    fs::rename(tmp, side)
}

fn publish_with(part: &Path, target: &Path, link: impl Fn(&Path, &Path) -> io::Result<()>) -> io::Result<PathBuf> {
    loop {
        let candidate = unique(target);
        match link(part, &candidate) {
            Ok(()) => { fs::remove_file(part)?; return Ok(candidate); }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) if matches!(e.kind(), io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied) => {
                loop {
                    let candidate = unique(target);
                    match OpenOptions::new().write(true).create_new(true).open(&candidate) {
                        Ok(file) => {
                            drop(file);
                            if let Err(e) = fs::rename(part, &candidate) { let _ = fs::remove_file(&candidate); return Err(e); }
                            return Ok(candidate);
                        }
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                        Err(e) => return Err(e),
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Metadata { transfer_id: String, size: u64, sha256: String, received: u64 }
#[derive(Default)]
pub(crate) struct Inbound { target: PathBuf, meta: Option<Metadata> }
impl Inbound {
    pub(crate) fn begin(&mut self, transfer_id: &str, size: u64, sha256: &str, target: &Path) -> io::Result<u64> {
        if self.meta.is_some() { return Err(io::Error::other("transfer already active")); }
        if let Some(parent) = target.parent() { fs::create_dir_all(parent)?; }
        let part = suffix(target, ".novapart"); let side = suffix(target, ".novapart.json");
        let meta = match fs::read(&side) {
            Ok(bytes) => {
                let m: Metadata = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
                if m.transfer_id != transfer_id || m.size != size || !m.sha256.eq_ignore_ascii_case(sha256) || m.received > size || fs::metadata(&part)?.len() != m.received {
                    return Err(io::Error::other("incompatible partial transfer"));
                }
                m
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut opts = OpenOptions::new(); opts.write(true).create_new(true);
                #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; opts.mode(0o600); }
                opts.open(&part)?;
                let m = Metadata { transfer_id: transfer_id.into(), size, sha256: sha256.into(), received: 0 };
                if let Err(e) = write_sidecar(&side, &m) { let _ = fs::remove_file(&part); return Err(e); }
                m
            }
            Err(e) => return Err(e),
        };
        let received = meta.received; self.target = target.to_path_buf(); self.meta = Some(meta); Ok(received)
    }
    pub(crate) fn chunk(&mut self, offset: u64, bytes: &[u8]) -> io::Result<u64> {
        let m = self.meta.as_mut().ok_or_else(|| io::Error::other("no active transfer"))?;
        if offset != m.received || offset.checked_add(bytes.len() as u64).is_none_or(|n| n > m.size) { return Err(io::Error::other("invalid offset or size")); }
        let mut f = OpenOptions::new().write(true).open(suffix(&self.target, ".novapart"))?;
        f.seek(SeekFrom::Start(offset))?;
        if let Err(e) = f.write_all(bytes) { let _ = f.set_len(offset); return Err(e); }
        m.received += bytes.len() as u64;
        if let Err(e) = write_sidecar(&suffix(&self.target, ".novapart.json"), m) {
            m.received = offset; let _ = f.set_len(offset); return Err(e);
        }
        Ok(m.received)
    }
    pub(crate) fn finish(&mut self) -> io::Result<PathBuf> {
        let m = self.meta.as_ref().ok_or_else(|| io::Error::other("no active transfer"))?;
        let part = suffix(&self.target, ".novapart");
        let mut f = fs::File::open(&part)?; let mut hash = Sha256::new(); let mut buf = [0; 65536]; let mut size = 0u64;
        loop { let n = f.read(&mut buf)?; if n == 0 { break; } hash.update(&buf[..n]); size += n as u64; }
        if size != m.size || size != m.received || !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(&m.sha256) {
            self.cancel()?; return Err(io::Error::other("El archivo llegó dañado"));
        }
        drop(f);
        let final_path = publish_with(&part, &self.target, |from, to| fs::hard_link(from, to))?;
        fs::remove_file(suffix(&self.target, ".novapart.json"))?; self.meta = None; Ok(final_path)
    }
    pub(crate) fn cancel(&mut self) -> io::Result<()> {
        for path in [suffix(&self.target, ".novapart"), suffix(&self.target, ".novapart.json")] {
            match fs::remove_file(path) { Ok(()) => (), Err(e) if e.kind() == io::ErrorKind::NotFound => (), Err(e) => return Err(e) }
        }
        self.meta = None; Ok(())
    }
}

pub(crate) struct Handler { transfers: HashMap<String, Inbound>, default: Option<PathBuf> }
impl Handler {
    pub(crate) fn new() -> Self {
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).or_else(|| if cfg!(windows) { std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()) } else { None });
        let default = home.map(|h| default_dir(Path::new(&h), cfg!(windows)));
        if let Some(dir) = &default { clean_stale(dir, Duration::from_secs(24 * 60 * 60)); }
        Self { transfers: HashMap::new(), default }
    }
    pub(crate) fn dispatch(&mut self, message: Message) -> Result<Message, (ErrorCode, String)> {
        let invalid = |s: String| (ErrorCode::Invalid, s);
        match message {
            Message::FileOffer(o) => {
                let reject = |code: &str, message: String| Message::FileReject(FileReject { transfer_id: o.transfer_id.clone(), code: code.into(), message });
                if let Some(existing) = self.transfers.get(&o.transfer_id) {
                    let m = existing.meta.as_ref().expect("active transfer");
                    let same_target = self.default.as_deref().map_or_else(|| o.path.as_deref().and_then(|p| resolve_target(Some(p), &o.name, Path::new("")).ok()), |dir| resolve_target(o.path.as_deref(), &o.name, dir).ok());
                    if same_target.as_deref() == Some(existing.target.as_path()) && m.size == o.size && m.sha256.eq_ignore_ascii_case(&o.sha256) {
                        return Ok(Message::FileAccept(FileAccept { transfer_id: o.transfer_id, offset: m.received }));
                    }
                    return Ok(reject("Busy", "transfer already active".into()));
                }
                if self.transfers.len() >= 4 { return Ok(reject("Busy", "too many transfers".into())); }
                if !nova_proto::valid_file_size(o.size) || !nova_proto::valid_file_sha256(&o.sha256) || o.transfer_id.is_empty() { return Ok(reject("Invalid", "invalid offer".into())); }
                let default = match &self.default { Some(dir) => dir.as_path(), None if o.path.is_some() => Path::new(""), None => return Ok(reject("Invalid", "home directory unavailable".into())) };
                let target = match resolve_target(o.path.as_deref(), &o.name, default) { Ok(target) => target, Err(e) => return Ok(reject("Invalid", e)) };
                let mut inbound = Inbound::default();
                match inbound.begin(&o.transfer_id, o.size, &o.sha256, &target) {
                    Ok(offset) => { self.transfers.insert(o.transfer_id.clone(), inbound); Ok(Message::FileAccept(FileAccept { transfer_id: o.transfer_id, offset })) }
                    Err(e) => Ok(reject("Invalid", e.to_string())),
                }
            }
            Message::FileChunk(c) => {
                let bytes = STANDARD.decode(&c.data).map_err(|e| invalid(e.to_string()))?;
                if !nova_proto::valid_file_chunk_size(bytes.len()) { return Err(invalid("chunk too large".into())); }
                let inbound = self.transfers.get_mut(&c.transfer_id).ok_or_else(|| invalid("unknown transfer".into()))?;
                let offset = inbound.chunk(c.offset, &bytes).map_err(crate::io_error)?;
                Ok(Message::FileAck(FileAck { transfer_id: c.transfer_id, offset }))
            }
            Message::FileDone(d) => {
                let result = match self.transfers.remove(&d.transfer_id) { Some(mut inbound) => inbound.finish(), None => Err(io::Error::other("unknown transfer")) };
                let (ok, path, error) = match result { Ok(path) => (true, Some(path.to_string_lossy().into_owned()), None), Err(e) => (false, None, Some(e.to_string())) };
                Ok(Message::FileResult(FileResult { transfer_id: d.transfer_id, ok, path, error }))
            }
            Message::FileCancel(c) => {
                if let Some(mut inbound) = self.transfers.remove(&c.transfer_id) { inbound.cancel().map_err(crate::io_error)?; }
                Ok(Message::FileResult(FileResult { transfer_id: c.transfer_id, ok: false, path: None, error: Some("cancelado".into()) }))
            }
            _ => Err((ErrorCode::Unsupported, "unsupported request".into())),
        }
    }
}

pub(crate) fn is_file(message: &Message) -> bool { matches!(message, Message::FileOffer(_) | Message::FileChunk(_) | Message::FileDone(_) | Message::FileCancel(_)) }

pub(crate) fn clean_stale(dir: &Path, max_age: Duration) {
    let Ok(entries) = fs::read_dir(dir) else { return; };
    for entry in entries.flatten() {
        let path = entry.path(); let name = entry.file_name(); let name = name.to_string_lossy();
        if !(name.ends_with(".novapart") || name.ends_with(".novapart.json")) { continue; }
        if entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|age| age > max_age) { let _ = fs::remove_file(path); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::Duration};
    use tempfile::tempdir;
    const HASH: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    #[test]
    fn fallback_reserves_unique_name() {
        let t = tempdir().unwrap(); let target = t.path().join("file.txt"); let part = t.path().join("part");
        fs::write(&target, b"existing").unwrap(); fs::write(&part, b"new").unwrap();
        let path = publish_with(&part, &target, |_, _| Err(io::Error::from(io::ErrorKind::PermissionDenied))).unwrap();
        assert_eq!(path, t.path().join("file (1).txt")); assert_eq!(fs::read(path).unwrap(), b"new"); assert_eq!(fs::read(target).unwrap(), b"existing"); assert!(!part.exists());
    }
    #[test]
    fn sidecar_update_failure_preserves_metadata_and_partial() {
        let t = tempdir().unwrap(); let target = t.path().join("file");
        let mut r = Inbound::default(); r.begin("id", 5, HASH, &target).unwrap();
        let side = suffix(&target, ".novapart.json");
        let before = fs::read(&side).unwrap();
        fs::create_dir(suffix(&side, ".tmp")).unwrap();
        assert!(r.chunk(0, b"he").is_err());
        assert_eq!(fs::read(&side).unwrap(), before);
        assert_eq!(fs::metadata(suffix(&target, ".novapart")).unwrap().len(), 0);
    }
    #[test]
    fn paths() {
        let t = tempdir().unwrap();
        assert_eq!(default_dir(t.path(), false), t.path().join("Nova/Recibidos"));
        assert_eq!(default_dir(t.path(), true), t.path().join("Documents/Nova/Recibidos"));
        let file = t.path().join("a.txt");
        assert_eq!(resolve_target(Some(file.to_str().unwrap()), "n", t.path()).unwrap(), file);
        assert_eq!(resolve_target(Some(t.path().to_str().unwrap()), "n", t.path()).unwrap(), t.path().join("n"));
        assert_eq!(resolve_target(Some(&format!("{}/new/", t.path().display())), "n", t.path()).unwrap(), t.path().join("new/n"));
        assert_eq!(resolve_target(None, "n", t.path()).unwrap(), t.path().join("n"));
        assert!(resolve_target(Some("relative"), "n", t.path()).is_err());
        assert!(resolve_target(Some("/tmp/../x"), "n", t.path()).is_err());
        fs::write(&file, b"old").unwrap();
        fs::write(t.path().join("a (1).txt"), b"old").unwrap();
        assert_eq!(unique(&file), t.path().join("a (2).txt"));
    }
    #[test]
    fn receive_resume_and_unique() {
        let t = tempdir().unwrap(); let target = t.path().join("sub/a.txt");
        let mut r = Inbound::default();
        assert_eq!(r.begin("id", 5, HASH, &target).unwrap(), 0);
        assert_eq!(r.chunk(0, b"he").unwrap(), 2);
        assert!(r.chunk(0, b"bad").is_err());
        drop(r);
        let mut r = Inbound::default();
        assert_eq!(r.begin("id", 5, HASH, &target).unwrap(), 2);
        assert_eq!(r.chunk(2, b"llo").unwrap(), 5);
        fs::write(&target, b"original").unwrap();
        let final_path = r.finish().unwrap();
        assert_eq!(final_path, t.path().join("sub/a (1).txt"));
        assert_eq!(fs::read(final_path).unwrap(), b"hello");
        assert_eq!(fs::read(target).unwrap(), b"original");
        assert!(!t.path().join("sub/a.txt.novapart.json").exists());
    }
    #[test]
    fn corrupted_cancel_and_cleanup() {
        let t = tempdir().unwrap(); let target = t.path().join("a");
        let mut r = Inbound::default(); r.begin("id", 5, HASH, &target).unwrap();
        r.chunk(0, b"xxxxx").unwrap();
        assert_eq!(r.finish().unwrap_err().to_string(), "El archivo llegó dañado");
        assert!(!t.path().join("a.novapart").exists());
        assert!(!t.path().join("a.novapart.json").exists());
        r.begin("id", 5, HASH, &target).unwrap(); r.cancel().unwrap();
        assert!(!t.path().join("a.novapart").exists());
        assert!(!t.path().join("a.novapart.json").exists());
        fs::write(t.path().join("old.novapart"), b"x").unwrap();
        fs::write(t.path().join("old.novapart.json"), b"x").unwrap();
        fs::write(t.path().join("keep"), b"x").unwrap();
        clean_stale(t.path(), Duration::ZERO);
        assert!(!t.path().join("old.novapart").exists());
        assert!(!t.path().join("old.novapart.json").exists());
        assert!(t.path().join("keep").exists());
    }
}
