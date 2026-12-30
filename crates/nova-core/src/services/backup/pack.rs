use std::{fs::File, path::Path};
use super::{collect::Warning, seal::{self, BackupKeys}, tree};

pub(crate) struct Meta<'a> { pub created_at: i64, pub schema: i64, pub excluded: &'a [String], pub skipped: u64, pub warnings: &'a [Warning] }
#[derive(Debug)] pub(crate) enum PackError { Io, Keys, Verify }
impl std::fmt::Display for PackError { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{:?}", self) } }
const BLOCK: usize = 64 * 1024;
enum Message { Data(Vec<u8>), End }
struct Sender { tx: std::sync::mpsc::SyncSender<Message>, buf: Vec<u8> }
impl std::io::Write for Sender {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let n = data.len().min(BLOCK - self.buf.len());
        self.buf.extend_from_slice(&data[..n]);
        if self.buf.len() == BLOCK { self.flush()?; }
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if !self.buf.is_empty() {
            let buf = std::mem::replace(&mut self.buf, Vec::with_capacity(BLOCK));
            self.tx.send(Message::Data(buf)).map_err(|_| std::io::ErrorKind::BrokenPipe)?;
        }
        Ok(())
    }
}
struct Receiver { rx: std::sync::mpsc::Receiver<Message>, buf: std::io::Cursor<Vec<u8>>, done: bool }
impl std::io::Read for Receiver {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() { return Ok(0); }
        loop {
            let n = self.buf.read(out)?;
            if n != 0 { return Ok(n); }
            if self.done { return Ok(0); }
            match self.rx.recv() {
                Ok(Message::Data(data)) => self.buf = std::io::Cursor::new(data),
                Ok(Message::End) => self.done = true,
                Err(_) => return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "archive builder failed")),
            }
        }
    }
}
#[derive(serde::Serialize)]
struct Manifest<'a> { format: u8, core_version: &'static str, schema: i64, created_at: i64, files: &'a [tree::Entry], excluded: &'a [String], skipped: u64, warnings: Warnings<'a> }
struct Warnings<'a>(&'a [Warning]);
impl serde::Serialize for Warnings<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for warning in self.0 { seq.serialize_element(match warning { Warning::MemoryBusy => "memory_busy", Warning::MemoryUnreadable => "memory_unreadable" })?; }
        seq.end()
    }
}
fn header(size: u64, mtime: u64) -> tar::Header {
    let mut h = tar::Header::new_gnu(); h.set_entry_type(tar::EntryType::Regular); h.set_size(size); h.set_mode(0o600); h.set_uid(0); h.set_gid(0); h.set_mtime(mtime); h.set_cksum(); h
}
fn build(staging: &Path, files: &[tree::Entry], meta: &Meta, tx: std::sync::mpsc::SyncSender<Message>) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let time = u64::try_from(meta.created_at).map_err(|_| std::io::ErrorKind::InvalidInput)?;
    let manifest = Manifest { format: 1, core_version: env!("CARGO_PKG_VERSION"), schema: meta.schema, created_at: meta.created_at, files, excluded: meta.excluded, skipped: meta.skipped, warnings: Warnings(meta.warnings) };
    // Count JSON first, then serialize directly into tar without retaining it in memory.
    struct Counter(u64);
    impl Write for Counter { fn write(&mut self, data: &[u8]) -> std::io::Result<usize> { self.0 = self.0.checked_add(data.len() as u64).ok_or(std::io::ErrorKind::InvalidData)?; Ok(data.len()) } fn flush(&mut self) -> std::io::Result<()> { Ok(()) } }
    let mut count = Counter(0); serde_json::to_writer(&mut count, &manifest)?;
    let sender = Sender { tx, buf: Vec::with_capacity(BLOCK) };
    let gzip = flate2::write::GzEncoder::new(sender, flate2::Compression::default());
    let mut tar = tar::Builder::new(gzip);
    let mut h = header(count.0, time); h.set_path("manifest.json")?; h.set_cksum();
    tar.get_mut().write_all(h.as_bytes())?;
    serde_json::to_writer(tar.get_mut(), &manifest)?;
    let padding = (512 - count.0 % 512) % 512;
    tar.get_mut().write_all(&[0u8; 512][..padding as usize])?;
    for entry in files {
        let mut file = File::open(staging.join(&entry.path))?;
        if !file.metadata()?.is_file() || file.metadata()?.len() != entry.bytes { return Err(std::io::ErrorKind::InvalidData.into()); }
        let mut h = header(entry.bytes, time);
        tar.append_data(&mut h, &entry.path, (&mut file).take(entry.bytes))?;
        let mut extra = [0]; if file.read(&mut extra)? != 0 || file.metadata()?.len() != entry.bytes { return Err(std::io::ErrorKind::InvalidData.into()); }
    }
    let gzip = tar.into_inner()?; let mut sender = gzip.finish()?; sender.flush()?;
    sender.tx.send(Message::End).map_err(|_| std::io::ErrorKind::BrokenPipe)?;
    Ok(())
}
/// gzip(tar(manifest.json, files...)) of `staging`, sealed and verified into `out`, in constant memory.
pub(crate) fn pack(staging: &Path, files: &[tree::Entry], meta: &Meta, keys: &BackupKeys, out: &mut File) -> Result<seal::Sealed, PackError> {
    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        let worker = scope.spawn(move || build(staging, files, meta, tx));
        let reader = Receiver { rx, buf: std::io::Cursor::new(Vec::new()), done: false };
        let sealed = seal::seal_verified(keys, reader, out);
        let built = worker.join().map_err(|_| PackError::Io)?;
        let sealed = sealed.map_err(|e| match e { seal::SealError::Io => PackError::Io, seal::SealError::Unsupported | seal::SealError::WrongPassphrase => PackError::Keys, seal::SealError::Corrupt => PackError::Verify })?;
        built.map_err(|_| PackError::Io)?;
        Ok(sealed)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::{Read, Seek, SeekFrom}, fs::OpenOptions};
    use sha2::{Digest, Sha256};
    const PASS: &str = "correct horse battery staple";
    fn entry(path: &str, data: &[u8]) -> tree::Entry { tree::Entry { path: path.into(), bytes: data.len() as u64, sha256: format!("{:x}", Sha256::digest(data)) } }
    fn meta() -> Meta<'static> { Meta { created_at: 123456, schema: 42, excluded: &[], skipped: 3, warnings: &[] } }
    fn output(t: &tempfile::TempDir) -> File { OpenOptions::new().read(true).write(true).create_new(true).open(t.path().join("out")).unwrap() }
    #[test] fn roundtrip_manifest_headers_long_and_large() {
        let t = tempfile::tempdir().unwrap(); let stage = t.path().join("stage"); fs::create_dir(&stage).unwrap();
        let long = "a".repeat(180); let big = vec![37; 5 * 1024 * 1024];
        fs::write(stage.join(&long), b"hello").unwrap(); fs::write(stage.join("big"), &big).unwrap();
        let files = vec![entry(&long,b"hello"), entry("big",&big)];
        let excluded = vec!["other".to_string()]; let warnings = [Warning::MemoryBusy, Warning::MemoryUnreadable];
        let meta = Meta { excluded: &excluded, warnings: &warnings, ..meta() };
        let keys = BackupKeys::create_test(PASS).unwrap(); let mut out = output(&t);
        pack(&stage, &files, &meta, &keys, &mut out).unwrap(); out.seek(SeekFrom::Start(0)).unwrap();
        let mut gz = Vec::new(); seal::open(PASS, &mut out, &mut gz).unwrap();
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(&gz[..])); let mut entries = archive.entries().unwrap();
        let mut first = entries.next().unwrap().unwrap(); assert_eq!(first.path().unwrap().as_ref(), Path::new("manifest.json"));
        assert_eq!(first.header().mode().unwrap(),0o600); assert_eq!(first.header().uid().unwrap(),0); assert_eq!(first.header().gid().unwrap(),0); assert_eq!(first.header().mtime().unwrap(),123456);
        let mut manifest = String::new(); first.read_to_string(&mut manifest).unwrap(); drop(first);
        let manifest: serde_json::Value = serde_json::from_str(&manifest).unwrap();
        assert_eq!(manifest["format"],1); assert_eq!(manifest["core_version"],env!("CARGO_PKG_VERSION")); assert_eq!(manifest["schema"],42); assert_eq!(manifest["created_at"],123456); assert_eq!(manifest["excluded"],serde_json::json!(["other"])); assert_eq!(manifest["skipped"],3); assert_eq!(manifest["warnings"],serde_json::json!(["memory_busy","memory_unreadable"]));
        for (i, expected) in files.iter().enumerate() {
            let mut item = entries.next().unwrap().unwrap(); assert_eq!(item.path().unwrap().as_ref(),Path::new(&expected.path)); assert!(item.header().entry_type().is_file()); assert_eq!(item.header().mode().unwrap(),0o600); assert_eq!(item.header().uid().unwrap(),0); assert_eq!(item.header().gid().unwrap(),0); assert_eq!(item.header().mtime().unwrap(),123456);
            let mut data = Vec::new(); item.read_to_end(&mut data).unwrap(); assert_eq!(data.len() as u64, expected.bytes); assert_eq!(format!("{:x}",Sha256::digest(&data)),expected.sha256);
            assert_eq!(manifest["files"][i],serde_json::json!({"path":expected.path,"bytes":expected.bytes,"sha256":expected.sha256}));
        }
        assert!(entries.next().is_none());
    }
    #[test] fn missing_file_fails() { let t=tempfile::tempdir().unwrap(); let keys=BackupKeys::create_test(PASS).unwrap(); let mut out=output(&t); assert!(pack(t.path(), &[entry("missing",b"x")], &meta(), &keys, &mut out).is_err()); }
    #[test] fn size_mismatch_fails() { let t=tempfile::tempdir().unwrap(); fs::write(t.path().join("input"),b"xx").unwrap(); let keys=BackupKeys::create_test(PASS).unwrap(); let mut out=output(&t); assert!(pack(t.path(), &[entry("input",b"x")], &meta(), &keys, &mut out).is_err()); }
}
