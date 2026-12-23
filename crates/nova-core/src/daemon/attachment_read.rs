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
    let work = state_dir.join("brain/root/work").canonicalize().ok()?;
    let path = work.join(&request.path).canonicalize().ok()?;
    if !path.starts_with(&work) || !std::fs::metadata(&path).ok()?.is_file() { return None; }
    let mut file = std::fs::File::open(&path).ok()?;
    let metadata = file.metadata().ok()?;
    let size = metadata.len();
    if !metadata.is_file() || size > MAX_IMAGE_SIZE || request.offset > size { return None; }
    file.seek(SeekFrom::Start(request.offset)).ok()?;
    let length = (size - request.offset).min(MAX_FILE_CHUNK_SIZE as u64) as usize;
    let mut data = vec![0; length];
    file.read_exact(&mut data).ok()?;
    if request.offset == 0 && crate::services::attachment_retention::touch(&path).is_err() { eprintln!("attachment retention touch failed"); }
    Some(ControlFilesAttachmentResult { ok: true, data: Some(STANDARD.encode(data)), size: Some(size), mime: Some(mime.into()), error: None })
}
