use base64::{engine::general_purpose::STANDARD, Engine};
use nova_proto::{ControlFilesAttachmentRead, ControlFilesAttachmentResult, MAX_FILE_CHUNK_SIZE};
use std::{io::{Read, Seek, SeekFrom}, path::Path};

const MAX_IMAGE_SIZE: u64 = 20 * 1024 * 1024;

pub(crate) fn unavailable() -> ControlFilesAttachmentResult {
    ControlFilesAttachmentResult { ok: false, data: None, size: None, mime: None, error: Some("Adjunto no disponible".into()) }
}

pub(crate) fn read(state_dir: &Path, request: &ControlFilesAttachmentRead) -> ControlFilesAttachmentResult {
    read_inner(state_dir, request).unwrap_or_else(unavailable)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink, time::{Duration, SystemTime}, sync::mpsc};

    #[test]
    fn unsafe_attachments_are_unavailable() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("brain/root/work"); let dir = work.join("attachments/chat");
        fs::create_dir_all(&dir).unwrap();
        let outside = tmp.path().join("outside"); fs::create_dir(&outside).unwrap();
        let secret = outside.join("secret.png"); fs::write(&secret, b"secret").unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        fs::File::open(&secret).unwrap().set_times(fs::FileTimes::new().set_modified(old)).unwrap();
        let original = fs::metadata(&secret).unwrap().modified().unwrap();
        symlink(&secret, dir.join("link.png")).unwrap();
        fs::hard_link(&secret, dir.join("hard.png")).unwrap();
        rustix::fs::mknodat(rustix::fs::CWD, dir.join("fifo.png"), rustix::fs::FileType::Fifo, rustix::fs::Mode::from_bits_truncate(0o600), rustix::fs::makedev(0,0)).unwrap();
        symlink(&outside, work.join("attachments/escape")).unwrap();
        for path in ["attachments/chat/link.png", "attachments/chat/hard.png", "attachments/chat/fifo.png", "attachments/escape/secret.png"] {
            let (tx, rx) = mpsc::channel(); let state = tmp.path().to_owned(); let path = path.to_owned();
            std::thread::spawn(move || { let result = read(&state, &ControlFilesAttachmentRead { path, offset:0 }); tx.send(result).unwrap(); });
            let result = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(!result.ok); assert_eq!(result.error.as_deref(), Some("Adjunto no disponible"));
            assert_eq!(fs::metadata(&secret).unwrap().modified().unwrap(), original);
        }
        fs::create_dir_all(outside.join("attachments/chat")).unwrap();
        fs::hard_link(&secret, outside.join("attachments/chat/secret.png")).unwrap();
        fs::rename(&work, tmp.path().join("moved-work")).unwrap(); symlink(&outside, &work).unwrap();
        let result = read(tmp.path(), &ControlFilesAttachmentRead { path:"attachments/chat/secret.png".into(), offset:0 });
        assert!(!result.ok); assert_eq!(result.error.as_deref(), Some("Adjunto no disponible"));
        assert_eq!(fs::metadata(secret).unwrap().modified().unwrap(), original);
    }
}

fn read_inner(state_dir: &Path, request: &ControlFilesAttachmentRead) -> Option<ControlFilesAttachmentResult> {
    // Wire paths always use forward slashes, regardless of the core's platform.
    let mut parts = request.path.split('/');
    let (Some("attachments"), Some(conversation), Some(name), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return None };
    if conversation.is_empty() || conversation.len() > 128 || conversation == "." || conversation == ".."
        || !conversation.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        || name.is_empty() || name == "." || name == ".." || name.contains('\\') {
        return None;
    }
    let extension = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
    let mime = match extension.as_str() {
        "png" => "image/png", "jpg" | "jpeg" => "image/jpeg", "gif" => "image/gif", "webp" => "image/webp", _ => return None,
    };
    let root = crate::brain_fs::BrainRoot::open(&state_dir.join("brain/root/work")).ok()?;
    let mut file = root.open_file(Path::new(&request.path)).ok()?;
    let metadata = file.metadata().ok()?;
    let size = metadata.len();
    if !metadata.is_file() || size > MAX_IMAGE_SIZE || request.offset > size { return None; }
    file.seek(SeekFrom::Start(request.offset)).ok()?;
    let length = (size - request.offset).min(MAX_FILE_CHUNK_SIZE as u64) as usize;
    let mut data = vec![0; length];
    file.read_exact(&mut data).ok()?;
    if request.offset == 0 && crate::services::attachment_retention::touch(&file).is_err() { eprintln!("attachment retention touch failed"); }
    Some(ControlFilesAttachmentResult { ok: true, data: Some(STANDARD.encode(data)), size: Some(size), mime: Some(mime.into()), error: None })
}
