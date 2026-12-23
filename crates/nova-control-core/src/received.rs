use nova_proto::{FileAccept, FileAck, FileOffer, FileParty, FileReject, FileResult, Message};
use std::{collections::HashMap, fs::{self, OpenOptions}, io::{self, Read, Seek, SeekFrom, Write}, path::{Path, PathBuf}, time::{Duration, SystemTime, UNIX_EPOCH}};
use tokio::time::Instant;
use tokio::sync::watch;

/// A file successfully verified and stored in the application's files directory.
#[derive(Debug, Clone, PartialEq)]
pub struct ReceivedFile {
    pub transfer_id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub path: PathBuf,
    pub from: FileParty,
    /// Seconds since the Unix epoch.
    pub received_at: u64,
}

const IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const ORPHAN_AGE: Duration = Duration::from_secs(24 * 60 * 60);

struct Inbound { offer: FileOffer, part: PathBuf, side: PathBuf, file: Option<fs::File>, received: u64, last_activity: Instant }

pub(crate) struct Receiver {
    dir: Option<PathBuf>,
    transfers: HashMap<String, Inbound>,
    received: watch::Sender<Vec<ReceivedFile>>,
}

impl Receiver {
    pub(crate) fn new(dir: Option<PathBuf>, received: watch::Sender<Vec<ReceivedFile>>) -> Self {
        if let Some(dir) = &dir { cleanup_orphans(dir); }
        Self { dir, transfers: HashMap::new(), received }
    }

    pub(crate) fn evict_idle(&mut self) {
        let now = Instant::now();
        self.transfers.retain(|_, inbound| now.duration_since(inbound.last_activity) <= IDLE_TIMEOUT);
    }

    pub(crate) fn dispatch(&mut self, message: Message) -> Message {
        self.evict_idle();
        match message {
            Message::FileOffer(offer) => self.offer(offer),
            Message::FileChunk(chunk) => {
                let id = chunk.transfer_id.clone();
                let result = self.chunk(chunk);
                match result {
                    Ok(offset) => Message::FileAck(FileAck { transfer_id: id, offset }),
                    Err(error) => reject(id, "Invalid", error.to_string()),
                }
            }
            Message::FileDone(done) => {
                let id = done.transfer_id;
                match self.finish(&id) {
                    Ok(path) => Message::FileResult(FileResult { transfer_id: id, ok: true, path: Some(path.to_string_lossy().into_owned()), error: None }),
                    Err(error) => Message::FileResult(FileResult { transfer_id: id, ok: false, path: None, error: Some(error.to_string()) }),
                }
            }
            Message::FileCancel(cancel) => {
                let error = match self.transfers.remove(&cancel.transfer_id) {
                    Some(mut inbound) => { drop(inbound.file.take()); cleanup(&inbound).err().map(|e| e.to_string()).unwrap_or_else(|| "cancelado".into()) },
                    None => "cancelado".into(),
                };
                Message::FileResult(FileResult { transfer_id: cancel.transfer_id, ok: false, path: None, error: Some(error) })
            }
            _ => unreachable!("only file requests are dispatched"),
        }
    }

    fn offer(&mut self, offer: FileOffer) -> Message {
        let id = offer.transfer_id.clone();
        let Some(dir) = self.dir.as_ref() else { return reject(id, "Denied", "Este dispositivo no acepta archivos".into()) };
        if id.is_empty() || id.len() > 128 || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            || !nova_proto::valid_file_name(&offer.name) || !nova_proto::valid_file_size(offer.size)
            || !nova_proto::valid_file_sha256(&offer.sha256) || !nova_proto::valid_file_party(&offer.from)
            || !nova_proto::valid_file_party(&offer.to) {
            return reject(id, "Invalid", "invalid offer".into());
        }
        if let Some(inbound) = self.transfers.get_mut(&id) {
            return if inbound.offer == offer {
                inbound.last_activity = Instant::now();
                Message::FileAccept(FileAccept { transfer_id: id, offset: inbound.received })
            } else { reject(id, "Busy", "transfer already active".into()) };
        }
        if self.transfers.len() >= 4 { return reject(id, "Busy", "too many transfers".into()); }
        match begin(dir, offer) {
            Ok(inbound) => {
                let offset = inbound.received;
                self.transfers.insert(id.clone(), inbound);
                Message::FileAccept(FileAccept { transfer_id: id, offset })
            }
            Err(error) => reject(id, "Invalid", error.to_string()),
        }
    }

    fn chunk(&mut self, chunk: nova_proto::FileChunk) -> io::Result<u64> {
        if chunk.data.len() > nova_proto::MAX_FILE_CHUNK_SIZE.div_ceil(3) * 4 { return Err(io::Error::other("chunk too large")); }
        let bytes = decode_base64(&chunk.data)?;
        if !nova_proto::valid_file_chunk_size(bytes.len()) { return Err(io::Error::other("chunk too large")); }
        let inbound = self.transfers.get_mut(&chunk.transfer_id).ok_or_else(|| io::Error::other("unknown transfer"))?;
        if chunk.offset != inbound.received || chunk.offset.checked_add(bytes.len() as u64).is_none_or(|n| n > inbound.offer.size) {
            return Err(io::Error::other("invalid offset or size"));
        }
        let file = inbound.file.as_mut().expect("active transfer has an open partial");
        file.seek(SeekFrom::Start(chunk.offset))?;
        if let Err(error) = file.write_all(&bytes) { let _ = file.set_len(chunk.offset); return Err(error); }
        inbound.received += bytes.len() as u64;
        inbound.last_activity = Instant::now();
        Ok(inbound.received)
    }

    fn finish(&mut self, id: &str) -> io::Result<PathBuf> {
        let mut inbound = self.transfers.remove(id).ok_or_else(|| io::Error::other("unknown transfer"))?;
        drop(inbound.file.take());
        let mut file = fs::File::open(&inbound.part)?;
        let mut digest = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
        let mut size = 0u64; let mut buffer = [0u8; 65536];
        loop { let n = file.read(&mut buffer)?; if n == 0 { break; } digest.update(&buffer[..n]); size += n as u64; }
        let hash: String = digest.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect();
        if size != inbound.offer.size || size != inbound.received || !hash.eq_ignore_ascii_case(&inbound.offer.sha256) {
            drop(file); cleanup(&inbound)?; return Err(io::Error::other("El archivo llegó dañado"));
        }
        drop(file);
        let dir = self.dir.as_ref().expect("active transfer has directory");
        let path = publish(&inbound.part, &dir.join(&inbound.offer.name))?;
        if let Err(error) = fs::remove_file(&inbound.side) {
            eprintln!("cannot remove published file sidecar {}: {error}", inbound.side.display());
        }
        let offer = inbound.offer;
        let entry = ReceivedFile { transfer_id: offer.transfer_id, name: offer.name, mime: offer.mime, size: offer.size, path: path.clone(), from: offer.from, received_at: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() };
        self.received.send_modify(|files| files.push(entry));
        Ok(path)
    }
}

fn reject(transfer_id: String, code: &str, message: String) -> Message {
    Message::FileReject(FileReject { transfer_id, code: code.into(), message })
}

fn begin(dir: &Path, offer: FileOffer) -> io::Result<Inbound> {
    fs::create_dir_all(dir)?;
    let part = dir.join(format!(".nova-{}.novapart", offer.transfer_id));
    let side = dir.join(format!(".nova-{}.novapart.json", offer.transfer_id));
    match fs::symlink_metadata(&part) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match fs::remove_file(&side) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
        Ok(_) => (),
    }
    let (received, file) = match fs::read(&side) {
        Ok(bytes) => {
            let saved: FileOffer = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
            if saved != offer { return Err(io::Error::other("incompatible partial transfer")); }
            let metadata = fs::symlink_metadata(&part)?;
            if !metadata.file_type().is_file() || metadata.len() > offer.size { return Err(io::Error::other("incompatible partial transfer")); }
            (metadata.len(), OpenOptions::new().write(true).open(&part)?)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut options = OpenOptions::new(); options.write(true).create_new(true);
            #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; options.mode(0o600); }
            let file = options.open(&part)?;
            let result = (|| {
                let mut options = OpenOptions::new(); options.write(true).create_new(true);
                #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; options.mode(0o600); }
                let mut side_file = options.open(&side)?;
                serde_json::to_writer(&mut side_file, &offer).map_err(io::Error::other)?;
                side_file.flush()
            })();
            if let Err(error) = result { drop(file); let _ = fs::remove_file(&part); return Err(error); }
            (0, file)
        }
        Err(error) => return Err(error),
    };
    Ok(Inbound { offer, part, side, file: Some(file), received, last_activity: Instant::now() })
}

fn cleanup_orphans(dir: &Path) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => { eprintln!("cannot inspect file transfer directory {}: {error}", dir.display()); return; }
    };
    for entry in entries {
        let entry = match entry { Ok(entry) => entry, Err(error) => { eprintln!("cannot inspect file transfer entry: {error}"); continue; } };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(id) = name.strip_prefix(".nova-").and_then(|name| name.strip_suffix(".novapart.json").or_else(|| name.strip_suffix(".novapart"))) else { continue };
        if id.is_empty() || id.len() > 128 || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') { continue; }
        let metadata = match fs::symlink_metadata(entry.path()) { Ok(metadata) => metadata, Err(_) => continue };
        if !metadata.file_type().is_file() || !metadata.modified().ok().and_then(|modified| SystemTime::now().duration_since(modified).ok()).is_some_and(|age| age > ORPHAN_AGE) { continue; }
        if let Err(error) = fs::remove_file(entry.path()) { eprintln!("cannot remove old partial {}: {error}", entry.path().display()); }
    }
}

fn cleanup(inbound: &Inbound) -> io::Result<()> {
    for path in [&inbound.part, &inbound.side] {
        match fs::remove_file(path) { Ok(()) => (), Err(e) if e.kind() == io::ErrorKind::NotFound => (), Err(e) => return Err(e) }
    }
    Ok(())
}

fn publish(part: &Path, target: &Path) -> io::Result<PathBuf> {
    let stem = target.file_stem().unwrap_or_default().to_string_lossy();
    let ext = target.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    for index in 0u64.. {
        let candidate = if index == 0 { target.to_path_buf() } else { target.with_file_name(format!("{stem} ({index}){ext}")) };
        match fs::hard_link(part, &candidate) {
            Ok(()) => { fs::remove_file(part)?; return Ok(candidate); }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) if matches!(e.kind(), io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied) => {
                match OpenOptions::new().write(true).create_new(true).open(&candidate) {
                    Ok(mut output) => {
                        let result = fs::File::open(part).and_then(|mut source| io::copy(&mut source, &mut output));
                        drop(output);
                        if let Err(error) = result { let _ = fs::remove_file(&candidate); return Err(error); }
                        fs::remove_file(part)?; return Ok(candidate);
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

pub(crate) fn decode_base64(input: &str) -> io::Result<Vec<u8>> {
    fn digit(b: u8) -> Option<u8> { match b { b'A'..=b'Z' => Some(b - b'A'), b'a'..=b'z' => Some(b - b'a' + 26), b'0'..=b'9' => Some(b - b'0' + 52), b'+' => Some(62), b'/' => Some(63), _ => None } }
    let invalid = || io::Error::other("invalid base64");
    let bytes = input.as_bytes();
    if bytes.len() % 4 != 0 { return Err(invalid()); }
    let mut result = Vec::with_capacity(bytes.len() / 4 * 3);
    for (index, chunk) in bytes.chunks_exact(4).enumerate() {
        let a = digit(chunk[0]).ok_or_else(invalid)?; let b = digit(chunk[1]).ok_or_else(invalid)?;
        let last = index + 1 == bytes.len() / 4;
        let c = if chunk[2] == b'=' { 0 } else { digit(chunk[2]).ok_or_else(invalid)? };
        let d = if chunk[3] == b'=' { 0 } else { digit(chunk[3]).ok_or_else(invalid)? };
        if (!last && (chunk[2] == b'=' || chunk[3] == b'=')) || (chunk[2] == b'=' && (chunk[3] != b'=' || b & 15 != 0)) || (chunk[3] == b'=' && chunk[2] != b'=' && c & 3 != 0) { return Err(invalid()); }
        result.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' { result.push((b << 4) | (c >> 2)); }
        if chunk[3] != b'=' { result.push((c << 6) | d); }
    }
    Ok(result)
}
