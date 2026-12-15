use crate::{io_error, Handler, CHUNK, READ_CAP};
use base64::{engine::general_purpose::STANDARD, Engine};
use nova_proto::{
    ErrorCode, FsEntry, FsEntryKind, FsResult, FsStatResult, FsWrite, Message, WriteMode,
};
use std::{
    collections::HashMap,
    io::{self, Read, Seek, Write},
    path::Path,
    sync::{Arc, Mutex},
    time::UNIX_EPOCH,
};
use tokio::time::Instant;

pub(super) type Transfers = Arc<Mutex<HashMap<String, Option<Transfer>>>>;
struct Checkout {
    transfers: Transfers,
    key: String,
    active: bool,
}
impl Drop for Checkout {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut transfers = self.transfers.lock().expect("transfer mutex poisoned");
        if matches!(transfers.get(&self.key), Some(None)) {
            transfers.remove(&self.key);
        }
    }
}

pub(super) struct Transfer {
    file: tempfile::NamedTempFile,
    path: String,
    mode: WriteMode,
    unix_mode: Option<u32>,
    default_permissions: Option<std::fs::Permissions>,
    next: u64,
    size: u64,
    touched: Instant,
    timer_id: Arc<()>,
}

impl Handler {
    pub(super) async fn dispatch(
        &self,
        reference: &str,
        message: Message,
    ) -> Result<Vec<Message>, (ErrorCode, String)> {
        let handler = self.clone();
        let reference = reference.to_owned();
        tokio::task::spawn_blocking(move || handler.dispatch_blocking(&reference, message))
            .await
            .map_err(|e| (ErrorCode::Internal, e.to_string()))?
    }

    fn dispatch_blocking(
        &self,
        reference: &str,
        message: Message,
    ) -> Result<Vec<Message>, (ErrorCode, String)> {
        match message {
            Message::FsList(req) => {
                let dir = std::fs::read_dir(req.path).map_err(io_error)?;
                let mut entries = Vec::new();
                for entry in dir {
                    let entry = entry.map_err(io_error)?;
                    let metadata = std::fs::symlink_metadata(entry.path()).map_err(io_error)?;
                    entries.push(FsEntry {
                        name: entry.file_name().to_string_lossy().into_owned(),
                        kind: kind(metadata.file_type()),
                        size: metadata.len(),
                        mtime_ms: mtime_ms(&metadata),
                        unix_mode: mode(&metadata),
                    });
                }
                entries.sort_by(|a, b| a.name.cmp(&b.name));
                Ok(vec![result(Some(entries), None, 0, true)])
            }
            Message::FsStat(req) => {
                let metadata = std::fs::symlink_metadata(req.path).map_err(io_error)?;
                Ok(vec![Message::FsStatResult(FsStatResult {
                    kind: kind(metadata.file_type()),
                    size: metadata.len(),
                    mtime_ms: mtime_ms(&metadata),
                    unix_mode: mode(&metadata),
                    readonly: metadata.permissions().readonly(),
                })])
            }
            Message::InventoryRequest(_) => {
                Ok(vec![Message::InventoryReport(crate::inventory::gather())])
            }
            Message::FsRead(req) => {
                if req.length > READ_CAP {
                    return Err((ErrorCode::Invalid, "read exceeds size cap".into()));
                }
                let metadata = std::fs::metadata(&req.path).map_err(io_error)?;
                if !metadata.is_file() {
                    return Err((ErrorCode::Invalid, "read requires a regular file".into()));
                }
                let mut file = open_read(Path::new(&req.path))?;
                file.seek(std::io::SeekFrom::Start(req.offset))
                    .map_err(io_error)?;
                let mut data = Vec::new();
                file.take(req.length)
                    .read_to_end(&mut data)
                    .map_err(io_error)?;
                let count = data.len().div_ceil(CHUNK).max(1);
                Ok((0..count)
                    .map(|i| {
                        let start = i * CHUNK;
                        let end = (start + CHUNK).min(data.len());
                        result(
                            None,
                            Some(STANDARD.encode(&data[start..end])),
                            i as u64,
                            i + 1 == count,
                        )
                    })
                    .collect())
            }
            Message::FsWrite(req) => {
                self.write_chunk(reference, req)?;
                Ok(vec![result(None, None, 0, true)])
            }
            Message::FsMkdir(req) => {
                let mut builder = std::fs::DirBuilder::new();
                builder.recursive(req.parents);
                builder.create(&req.path).map_err(io_error)?;
                set_path_mode(Path::new(&req.path), req.unix_mode).map_err(io_error)?;
                Ok(vec![result(None, None, 0, true)])
            }
            _ => Err((ErrorCode::Unsupported, "unsupported request".into())),
        }
    }

    fn write_chunk(&self, id: &str, req: FsWrite) -> Result<(), (ErrorCode, String)> {
        let invalid = || (ErrorCode::Invalid, "invalid write transfer".into());
        let mut transfers = self.transfers.lock().expect("transfer mutex poisoned");
        let now = Instant::now();
        let expired: Vec<_> = transfers
            .iter()
            .filter_map(|(key, value)| {
                value
                    .as_ref()
                    .filter(|t| now.duration_since(t.touched) >= self.idle)
                    .map(|_| key.clone())
            })
            .collect();
        let expired: Vec<_> = expired
            .iter()
            .filter_map(|key| transfers.remove(key).flatten())
            .collect();
        let key = req.transfer.as_deref().unwrap_or(id).to_owned();
        if matches!(transfers.get(&key), Some(None)) {
            drop(transfers);
            drop(expired);
            return Err((ErrorCode::Busy, "write transfer busy".into()));
        }
        let existing = if req.transfer.is_some() {
            match transfers.get_mut(&key) {
                Some(t) => t.take(),
                None => {
                    drop(transfers);
                    drop(expired);
                    return Err(invalid());
                }
            }
        } else {
            if req.seq != 0 || transfers.contains_key(&key) {
                drop(transfers);
                drop(expired);
                return Err(invalid());
            }
            if transfers.len() >= 8 {
                drop(transfers);
                drop(expired);
                return Err((ErrorCode::Busy, "too many write transfers".into()));
            }
            transfers.insert(key.clone(), None);
            None
        };
        drop(transfers);
        drop(expired);
        let mut checkout = Checkout {
            transfers: self.transfers.clone(),
            key: key.clone(),
            active: true,
        };
        let first = existing.is_none();
        let mut transfer = if let Some(t) = existing {
            if req.seq != t.next
                || req.path != t.path
                || req.write_mode != t.mode
                || req.unix_mode != t.unix_mode
            {
                return Err(invalid());
            }
            t
        } else {
            let path = Path::new(&req.path);
            match std::fs::metadata(path) {
                Ok(metadata) if !metadata.is_file() => {
                    return Err((ErrorCode::Invalid, "write requires a regular file".into()))
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(io_error(e)),
            }
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let mut builder = tempfile::Builder::new();
            builder.prefix(".nova-write-");
            #[cfg(unix)]
            if req.unix_mode.is_none() && req.write_mode != WriteMode::Append {
                use std::os::unix::fs::PermissionsExt;
                builder.permissions(std::fs::Permissions::from_mode(0o666));
            }
            let file = builder.tempfile_in(parent).map_err(io_error)?;
            let default_permissions =
                if req.unix_mode.is_none() && req.write_mode != WriteMode::Append {
                    Some(file.as_file().metadata().map_err(io_error)?.permissions())
                } else {
                    None
                };
            if req.unix_mode.is_none() && req.write_mode == WriteMode::Overwrite {
                match std::fs::metadata(path) {
                    Ok(metadata) => file
                        .as_file()
                        .set_permissions(metadata.permissions())
                        .map_err(io_error)?,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(io_error(e)),
                }
            }
            Transfer {
                file,
                path: req.path.clone(),
                mode: req.write_mode,
                unix_mode: req.unix_mode,
                default_permissions,
                next: 0,
                size: 0,
                touched: now,
                timer_id: Arc::new(()),
            }
        };
        let bytes = STANDARD
            .decode(&req.data)
            .map_err(|e| (ErrorCode::Invalid, e.to_string()))?;
        transfer.size = transfer
            .size
            .checked_add(bytes.len() as u64)
            .filter(|size| *size <= READ_CAP)
            .ok_or_else(invalid)?;
        transfer.file.write_all(&bytes).map_err(io_error)?;
        transfer.next = req.seq.checked_add(1).ok_or_else(invalid)?;
        transfer.touched = now;
        if req.last {
            publish(transfer)?;
        } else {
            transfer.touched = Instant::now();
            let timer_id = transfer.timer_id.clone();
            let deadline = transfer.touched + self.idle;
            {
                let mut transfers = self.transfers.lock().expect("transfer mutex poisoned");
                transfers.insert(key.clone(), Some(transfer));
                checkout.active = false;
            }
            if first {
                let weak = Arc::downgrade(&self.transfers);
                let idle = self.idle;
                tokio::spawn(async move {
                    let mut deadline = deadline;
                    loop {
                        tokio::time::sleep_until(deadline).await;
                        let Some(transfers) = weak.upgrade() else {
                            break;
                        };
                        let key = key.clone();
                        let timer_id = timer_id.clone();
                        let next = tokio::task::spawn_blocking(move || {
                            let mut map = transfers.lock().expect("transfer mutex poisoned");
                            match map.get(&key) {
                                Some(None) => Some(Instant::now() + idle),
                                Some(Some(t)) if Arc::ptr_eq(&t.timer_id, &timer_id) => {
                                    let deadline = t.touched + idle;
                                    if Instant::now() < deadline {
                                        Some(deadline)
                                    } else {
                                        let removed = map.remove(&key);
                                        drop(map);
                                        drop(removed);
                                        None
                                    }
                                }
                                _ => None,
                            }
                        })
                        .await
                        .ok()
                        .flatten();
                        match next {
                            Some(next) => deadline = next,
                            None => break,
                        }
                    }
                });
            }
        }
        Ok(())
    }
}

fn open_read(path: &Path) -> Result<std::fs::File, (ErrorCode, String)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = std::fs::OpenOptions::new();
        options
            .read(true)
            .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
        let file = options.open(path).map_err(io_error)?;
        if !file.metadata().map_err(io_error)?.is_file() {
            return Err((ErrorCode::Invalid, "read requires a regular file".into()));
        }
        // O_NONBLOCK has no effect on reads from regular files, so leave it set.
        Ok(file)
    }
    #[cfg(not(unix))]
    {
        // The pre-open metadata check remains vulnerable to path replacement here.
        std::fs::File::open(path).map_err(io_error)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn checked_out_transfer_returns_correlated_busy() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let handler = Handler::new("node", tx);
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("file").to_string_lossy().into_owned();
        let request = |id: &str, transfer: Option<String>, seq| {
            nova_proto::Envelope::new(
                id,
                "node",
                None,
                Message::FsWrite(FsWrite {
                    path: path.clone(),
                    data: STANDARD.encode(b"x"),
                    seq,
                    last: false,
                    transfer,
                    unix_mode: None,
                    write_mode: WriteMode::Create,
                }),
            )
        };
        handler.handle(request("first", None, 0)).await;
        assert!(matches!(
            rx.recv().await.unwrap().message,
            Message::FsResult(_)
        ));
        let held = handler
            .transfers
            .lock()
            .unwrap()
            .get_mut("first")
            .unwrap()
            .take()
            .unwrap();
        let checkout = Checkout {
            transfers: handler.transfers.clone(),
            key: "first".into(),
            active: true,
        };
        handler
            .handle(request("second", Some("first".into()), 1))
            .await;
        let response = rx.recv().await.unwrap();
        assert!(matches!(response.message, Message::Error(e) if e.code == ErrorCode::Busy));
        assert_eq!(response.r#ref.as_deref(), Some("second"));
        drop(checkout);
        drop(held);
    }

    #[tokio::test]
    async fn open_read_rejects_fifo() {
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            let tmp = tempfile::tempdir().unwrap();
            let fifo = tmp.path().join("fifo");
            assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
            // Unblock the old blocking open so the regression fails rather than hanging.
            let writer_path = fifo.clone();
            let writer = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(100));
                std::fs::OpenOptions::new().read(true).write(true).open(writer_path).unwrap()
            });
            let result = tokio::task::spawn_blocking(move || open_read(&fifo)).await.unwrap();
            let _writer = writer.join().unwrap();
            assert!(matches!(result, Err((ErrorCode::Invalid, message)) if message == "read requires a regular file"));
        }).await.expect("FIFO open blocked");
    }
}

fn publish(mut t: Transfer) -> Result<(), (ErrorCode, String)> {
    t.file.flush().map_err(io_error)?;
    if t.mode == WriteMode::Append {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
        }
        let mut target = options.open(&t.path).map_err(io_error)?;
        if !target.metadata().map_err(io_error)?.is_file() {
            return Err((ErrorCode::Invalid, "write requires a regular file".into()));
        }
        set_file_mode(&target, t.unix_mode).map_err(io_error)?;
        t.file.rewind().map_err(io_error)?;
        io::copy(&mut t.file, &mut target).map_err(io_error)?;
        target.sync_all().map_err(io_error)?;
    } else {
        if t.unix_mode.is_none() {
            let existing = if t.mode == WriteMode::Overwrite {
                match std::fs::metadata(&t.path) {
                    Ok(metadata) => Some(metadata.permissions()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                    Err(e) => return Err(io_error(e)),
                }
            } else {
                None
            };
            let permissions = existing.or(t.default_permissions);
            if let Some(permissions) = permissions {
                t.file
                    .as_file()
                    .set_permissions(permissions)
                    .map_err(io_error)?;
            }
        }
        set_file_mode(t.file.as_file(), t.unix_mode).map_err(io_error)?;
        t.file.as_file().sync_all().map_err(io_error)?;
        #[cfg(unix)]
        let parent_dir = std::fs::File::open(
            Path::new(&t.path)
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )
        .ok();
        match t.mode {
            WriteMode::Create => t.file.persist_noclobber(&t.path),
            WriteMode::Overwrite => t.file.persist(&t.path),
            _ => return Err((ErrorCode::Unsupported, "unknown write mode".into())),
        }
        .map_err(|e| io_error(e.error))?;
        #[cfg(unix)]
        {
            if let Some(dir) = parent_dir {
                let _ = dir.sync_all();
            }
        }
    }
    Ok(())
}
fn result(entries: Option<Vec<FsEntry>>, data: Option<String>, seq: u64, last: bool) -> Message {
    Message::FsResult(FsResult {
        entries,
        data,
        seq,
        last,
    })
}
fn mtime_ms(metadata: &std::fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |t| t.as_millis().min(u128::from(u64::MAX)) as u64)
}
fn kind(t: std::fs::FileType) -> FsEntryKind {
    if t.is_file() {
        return FsEntryKind::File;
    }
    if t.is_dir() {
        return FsEntryKind::Dir;
    }
    if t.is_symlink() {
        return FsEntryKind::Symlink;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if t.is_socket() {
            return FsEntryKind::Socket;
        }
        if t.is_fifo() {
            return FsEntryKind::Fifo;
        }
        if t.is_block_device() {
            return FsEntryKind::BlockDevice;
        }
        if t.is_char_device() {
            return FsEntryKind::CharDevice;
        }
    }
    FsEntryKind::Other
}
#[cfg(unix)]
fn mode(m: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    m.permissions().mode() & 0o7777
}
#[cfg(not(unix))]
fn mode(_: &std::fs::Metadata) -> u32 {
    0
}
#[cfg(unix)]
fn set_file_mode(file: &std::fs::File, mode: Option<u32>) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(mode) = mode {
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}
#[cfg(not(unix))]
fn set_file_mode(_: &std::fs::File, _: Option<u32>) -> io::Result<()> {
    Ok(())
}
#[cfg(unix)]
fn set_path_mode(path: &Path, mode: Option<u32>) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(mode) = mode {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}
#[cfg(not(unix))]
fn set_path_mode(_: &Path, _: Option<u32>) -> io::Result<()> {
    Ok(())
}
