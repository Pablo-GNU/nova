use crate::{conversations::OwnedSession, files};
use serde_json::{json, Value};
use std::{collections::HashMap, fs::File, io::Write, path::PathBuf, time::{Duration, Instant}};

const UNAVAILABLE: &str = "Archivo no disponible";

pub struct OpenedFile { pub name: String, pub mime: String, pub length: u64, pub file: File }

fn check_components(session: &crate::host::Session<'_>, root: &std::path::Path,
    relative: &std::path::Path) -> Option<()> {
    if relative.as_os_str().is_empty() || relative.components().any(|part| {
        !matches!(part, std::path::Component::Normal(_))
    }) { return None; }
    let mut current = root.to_path_buf();
    for component in relative.components() {
        current.push(component);
        let metadata = std::fs::symlink_metadata(&current).map_err(|error| {
            log_view_io(session, "No se pudo leer el archivo", &current, &error);
        }).ok()?;
        if metadata.file_type().is_symlink() { return None; }
    }
    Some(())
}

fn path_id(session: &crate::host::Session<'_>, path: &std::path::Path) -> Option<String> {
    let root = session.host.files_dir().ok()?;
    let relative = path.strip_prefix(&root).ok()?;
    check_components(session, &root, relative)?;
    files::contained_file(&root, path).map_err(|error| {
        log_view_io(session, "No se pudo comprobar el archivo", path, &error);
    }).ok()?;
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        log_view_io(session, "No se pudo leer el archivo", path, &error);
    }).ok()?;
    if !metadata.file_type().is_file() { return None; }
    #[cfg(target_os = "linux")]
    use std::os::unix::fs::MetadataExt;
    let identity = FileIdentity {
        name: relative.to_str()?.to_owned(),
        mime: None,
        #[cfg(target_os = "linux")]
        device: metadata.dev(),
        #[cfg(target_os = "linux")]
        inode: metadata.ino(),
    };
    let mut table = session.state.browser_files.lock().unwrap();
    if let Some((id, _)) = table.ids.iter().find(|(_, value)| {
        value.name == identity.name && same_identity(value, &metadata)
    }) { return Some(id.clone()); }
    for _ in 0..32 {
        let bytes = session.host.random().ok()?;
        let id = hex(&bytes[8..]);
        if !table.ids.contains_key(&id) { table.ids.insert(id.clone(), identity); return Some(id); }
    }
    None
}

/// Redact local paths from a value before it leaves a browser session.
pub fn seal(session: &crate::host::Session<'_>, value: Value) -> Value {
    let (Ok(file_root), Ok(state_root)) = (session.host.files_dir(), session.host.state_dir())
        else { return Value::Null };
    fn walk(
        session: &crate::host::Session<'_>, value: Value, error: bool,
        file_root: &std::path::Path, state_root: &std::path::Path,
    ) -> Value {
        match value {
            Value::String(text) => {
                let path = std::path::Path::new(&text);
                let files_match = path.is_absolute() && path.starts_with(file_root);
                let state_match = path.is_absolute() && path.starts_with(state_root);
                let is_file = files_match && (!state_match ||
                    file_root.components().count() > state_root.components().count());
                if is_file {
                    if let Some(id) = path_id(session, path) { return json!(id); }
                }
                if (files_match || state_match) && !text.chars().any(|ch|
                    ch.is_whitespace() || ch == '\'' || ch == '"') {
                    return json!(if error { "No se pudo acceder al archivo" } else { "" });
                }
                let roots = [file_root.to_string_lossy(), state_root.to_string_lossy()];
                let mut out = String::new();
                let mut rest = text.as_str();
                while let Some((start, length)) = roots.iter().filter(|root| !root.is_empty())
                    .filter_map(|root| rest.find(root.as_ref()).map(|pos| (pos, root.len())))
                    .min_by_key(|(pos, length)| (*pos, std::cmp::Reverse(*length))) {
                    out.push_str(&rest[..start]);
                    out.push('…');
                    let tail = &rest[start + length..];
                    let end = tail.find(|ch: char| ch.is_whitespace() || ch == '\'' || ch == '"')
                        .unwrap_or(tail.len());
                    rest = &tail[end..];
                }
                out.push_str(rest);
                Value::String(out)
            }
            Value::Array(values) => Value::Array(values.into_iter()
                .map(|value| walk(session, value, error, file_root, state_root)).collect()),
            Value::Object(values) => Value::Object(values.into_iter().map(|(key, value)| {
                let error_field = error || key.to_ascii_lowercase().contains("error");
                let safe_key = walk(session, Value::String(key), false, file_root, state_root)
                    .as_str().unwrap_or_default().to_owned();
                (safe_key, walk(session, value, error_field, file_root, state_root))
            }).collect()),
            other => other,
        }
    }
    walk(session, value, false, &file_root, &state_root)
}

#[derive(Default)]
pub struct BrowserFiles {
    ids: HashMap<String, FileIdentity>,
    uploads: HashMap<String, Upload>,
    finished: HashMap<String, (PathBuf, Instant)>,
    upload_dir: Option<PathBuf>,
    initialized: bool,
}
#[derive(Clone)]
struct FileIdentity {
    name: String,
    mime: Option<String>,
    #[cfg(target_os = "linux")]
    device: u64,
    #[cfg(target_os = "linux")]
    inode: u64,
}
struct Upload {
    path: PathBuf,
    file: File,
    size: u64,
    written: u64,
    last: Instant,
}
impl Drop for BrowserFiles {
    fn drop(&mut self) {
        self.uploads.clear();
        if let Some(dir) = self.upload_dir.take() {
            if let Err(error) = std::fs::remove_dir_all(dir) {
                eprintln!("No se pudo borrar la carga: …: {error}");
            }
        }
    }
}
impl BrowserFiles {
    fn expire(
        &mut self, now: Instant, picked: &mut crate::picked::PickedFiles, session: &OwnedSession,
    ) {
        let expired: Vec<_> = self.uploads.iter().filter(|(_, upload)| {
            now.saturating_duration_since(upload.last) >= Duration::from_secs(600)
        }).map(|(token, _)| token.clone()).collect();
        for token in expired {
            if let Some(upload) = self.uploads.remove(&token) {
                drop(upload.file);
                remove_upload(session, &upload.path);
            }
        }
        let expired: Vec<_> = self.finished.iter().filter(|(_, (_, last))| {
            now.saturating_duration_since(*last) >= Duration::from_secs(600)
        }).map(|(token, _)| token.clone()).collect();
        for token in expired {
            if let Some((path, _)) = self.finished.remove(&token) {
                picked.take(&token, now);
                remove_upload(session, &path);
            }
        }
    }
}

pub(crate) fn initialize(session: &OwnedSession) -> Result<(), String> {
    let mut state = session.state.browser_files.lock().unwrap();
    if state.initialized { return Ok(()); }
    let dir = root(session)?;
    let mut current = PathBuf::new();
    for component in dir.components() {
        match component {
            std::path::Component::ParentDir => return Err("Directorio de archivos no válido".into()),
            std::path::Component::CurDir => continue,
            std::path::Component::Prefix(_) => { current.push(component); continue; },
            _ => current.push(component),
        }
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_dir() => {},
            Ok(_) => return Err("Directorio de archivos no válido".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                log_io(session, "No se pudo leer el directorio de cargas", &current, &error);
                return Err("No se pudo leer el directorio de cargas".into());
            }
        }
    }
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            log_io(session, "No se pudo leer el directorio de cargas", &dir, &error);
            return Err("No se pudo leer el directorio de cargas".into());
        }
    };
    for entry in entries {
        let entry = entry.map_err(|error| {
            log_io(session, "No se pudo leer el directorio de cargas", &dir, &error);
            "No se pudo leer el directorio de cargas".to_string()
        })?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(suffix) = name.strip_prefix(".nova-upload-") else { continue };
        if suffix.len() != 32 || !suffix.bytes().all(|b| {
            b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
        }) {
            continue;
        }
        let path = entry.path();
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                log_io(session, "No se pudo leer una carga anterior", &path, &error);
                return Err("No se pudo leer una carga anterior".into());
            }
        };
        if metadata.file_type().is_dir() {
            std::fs::remove_dir_all(&path).map_err(|error| {
                log_io(session, "No se pudo borrar una carga anterior", &path, &error);
                "No se pudo borrar una carga anterior".to_string()
            })?;
        }
    }
    state.initialized = true;
    Ok(())
}

pub(crate) fn entropy(session: &OwnedSession) -> Result<[u8; 16], String> {
    let random = session.host.random().map_err(|_| "Aleatoriedad no disponible".to_string());
    let initialization = initialize(session);
    let mut state = session.state.browser_files.lock().unwrap();
    let mut picked = session.state.picked_files.lock().unwrap();
    state.expire(Instant::now(), &mut picked, session);
    let random = random?;
    initialization?;
    Ok(random)
}

fn root(session: &OwnedSession) -> Result<PathBuf, String> {
    session.host.files_dir().map_err(|_| "Directorio de archivos no disponible".into())
}

fn sealed_view_io_message(
    session: &crate::host::Session<'_>, action: &str, _path: &std::path::Path,
    error: &dyn std::fmt::Display,
) -> String {
    let message = format!("{action}: …: {error}");
    let value = seal(session, json!(message));
    value.as_str().unwrap_or("No se pudo acceder al archivo").to_owned()
}
fn log_view_io(
    session: &crate::host::Session<'_>, action: &str, path: &std::path::Path,
    error: &dyn std::fmt::Display,
) {
    eprintln!("{}", sealed_view_io_message(session, action, path, error));
}
fn log_io(
    session: &OwnedSession, action: &str, path: &std::path::Path, error: &dyn std::fmt::Display,
) {
    log_view_io(&session.view(), action, path, error);
}

fn remove_upload(session: &OwnedSession, path: &std::path::Path) {
    if let Err(error) = std::fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            log_io(session, "No se pudo borrar la carga", path, &error);
        }
    }
    if let Some(parent) = path.parent() {
        if let Err(error) = std::fs::remove_dir(parent) {
            if error.kind() != std::io::ErrorKind::NotFound {
                log_io(session, "No se pudo borrar el directorio de carga", parent, &error);
            }
        }
    }
}

fn checked_path(session: &crate::host::Session<'_>, id: &str)
    -> Result<(FileIdentity, PathBuf), String> {
    let identity = session.state.browser_files.lock().unwrap().ids.get(id).cloned()
        .ok_or(UNAVAILABLE)?;
    let root = session.host.files_dir().map_err(|_| UNAVAILABLE.to_string())?;
    check_components(session, &root, std::path::Path::new(&identity.name)).ok_or(UNAVAILABLE)?;
    let path = root.join(&identity.name);
    let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
        log_view_io(session, "No se pudo leer el archivo", &path, &error);
        UNAVAILABLE.to_string()
    })?;
    if !metadata.file_type().is_file() { return Err(UNAVAILABLE.into()); }
    files::contained_file(&root, &path).map_err(|error| {
        log_view_io(session, "No se pudo comprobar el archivo", &path, &error);
        UNAVAILABLE.to_string()
    })?;
    Ok((identity, path))
}

pub fn files_received(session: &OwnedSession) -> Result<Value, String> {
    entropy(session)?;
    let dir = root(session)?;
    let received = session.state.client.lock().unwrap().clone()
        .map(|client| client.received_files_snapshot()).unwrap_or_default();
    let mut list = files::received_snapshot(&dir, &received).map_err(|error| {
        log_io(session, "No se pudieron leer los archivos recibidos", &dir, &error);
        UNAVAILABLE.to_string()
    })?;
    let mut table = session.state.browser_files.lock().unwrap();
    let entries = list.as_array_mut().ok_or(UNAVAILABLE)?;
    entries.retain(|entry| entry["name"].as_str().is_some_and(|name| {
        let path = dir.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata.file_type().is_file(),
            Err(error) => {
                log_io(session, "No se pudo leer el archivo", &path, &error);
                false
            }
        }
    }));
    for entry in entries.iter_mut() {
        let name = entry["name"].as_str().ok_or(UNAVAILABLE)?.to_owned();
        let path = dir.join(&name);
        let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
            log_io(session, "No se pudo leer el archivo", &path, &error);
            UNAVAILABLE.to_string()
        })?;
        #[cfg(target_os = "linux")]
        use std::os::unix::fs::MetadataExt;
        let identity = FileIdentity {
            name: name.clone(),
            mime: entry["mime"].as_str().map(str::to_owned),
            #[cfg(target_os = "linux")]
            device: metadata.dev(),
            #[cfg(target_os = "linux")]
            inode: metadata.ino(),
        };
        let existing = table.ids.iter().find(|(_, value)| {
            value.name == name && same_identity(value, &metadata)
        }).map(|(id, _)| id.clone());
        let id = match existing {
            Some(id) => {
                table.ids.get_mut(&id).unwrap().mime = identity.mime.clone();
                id
            }
            None => {
                let mut candidate = None;
                for _ in 0..32 {
                    let bytes = session.host.random()
                        .map_err(|_| "Aleatoriedad no disponible".to_string())?;
                    let id = bytes[8..].iter().map(|b| format!("{b:02x}"))
                        .collect::<String>();
                    if !table.ids.contains_key(&id) { candidate = Some(id); break; }
                }
                let id = candidate.ok_or("No se pudo crear el identificador")?;
                table.ids.insert(id.clone(), identity);
                id
            }
        };
        entry["path"] = json!(id);
    }
    Ok(list)
}

#[cfg(target_os = "linux")]
fn same_identity(identity: &FileIdentity, metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.is_file() && identity.device == metadata.dev() && identity.inode == metadata.ino()
}
#[cfg(not(target_os = "linux"))]
fn same_identity(_: &FileIdentity, _: &std::fs::Metadata) -> bool { false }

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const O_NOFOLLOW: i32 = 0o400000;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const O_NOFOLLOW: i32 = 0o400000;
#[cfg(all(target_os = "linux", not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
compile_error!("browser file opening requires O_NOFOLLOW for this Linux architecture");

#[cfg(target_os = "linux")]
pub fn open_file(state: &crate::host::Bridge, host: &dyn crate::host::Host, id: &str)
    -> Option<OpenedFile> {
    use std::os::unix::fs::OpenOptionsExt;
    let session = crate::host::Session { state, host };
    let (identity, path) = checked_path(&session, id).ok()?;
    let file = std::fs::OpenOptions::new().read(true).custom_flags(O_NOFOLLOW).open(&path)
        .map_err(|error| log_view_io(&session, "No se pudo abrir el archivo", &path, &error)).ok()?;
    let metadata = file.metadata().map_err(|error| {
        log_view_io(&session, "No se pudo leer el archivo abierto", &path, &error);
    }).ok()?;
    if !same_identity(&identity, &metadata) { return None; }
    let name = std::path::Path::new(&identity.name).file_name()?.to_str()?.to_owned();
    let mime = identity.mime.unwrap_or_else(|| files::file_mime(&path).into());
    Some(OpenedFile { name, mime, length: metadata.len(), file })
}
#[cfg(not(target_os = "linux"))]
pub fn open_file(_: &crate::host::Bridge, _: &dyn crate::host::Host, _: &str)
    -> Option<OpenedFile> { None }

pub fn attachment_preview(session: &OwnedSession, id: &str) -> Result<Value, String> {
    entropy(session)?;
    open_file(&session.state, &*session.host, id).ok_or(UNAVAILABLE)?;
    Ok(json!(id))
}

pub type AttachmentFuture<'a> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<PathBuf, String>> + Send + 'a>,
>;
pub trait AttachmentClient: Send + Sync {
    fn fetch<'a>(&'a self, path: &'a str, dir: &'a std::path::Path) -> AttachmentFuture<'a>;
}
impl AttachmentClient for nova_control_core::ControlClient {
    fn fetch<'a>(&'a self, path: &'a str, dir: &'a std::path::Path) -> AttachmentFuture<'a> {
        Box::pin(async move { self.attachment_cached(path, dir).await
            .map_err(|error| error.to_string()) })
    }
}
pub async fn remote_attachment_preview(
    session: &OwnedSession, client: &dyn AttachmentClient, remote: &str,
) -> Result<String, String> {
    entropy(session)?;
    let mut parts = remote.split('/');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("attachments"), Some(a), Some(b), None)
            if !a.is_empty() && !b.is_empty() && a != "." && a != ".."
                && b != "." && b != ".." && !a.contains('\\') && !b.contains('\\') => {},
        _ => return Err(UNAVAILABLE.into()),
    }
    let dir = root(session)?.join("cache");
    let path = client.fetch(remote, &dir).await.map_err(|error| {
        log_io(session, "No se pudo obtener el adjunto", &dir, &error);
        UNAVAILABLE.to_string()
    })?;
    let view = crate::host::Session { state: &session.state, host: &*session.host };
    path_id(&view, &path).ok_or_else(|| UNAVAILABLE.to_string())
}

pub fn file_delete(session: &OwnedSession, id: &str) -> Result<(), String> {
    entropy(session)?;
    let (identity, _) = checked_path(&session.view(), id)?;
    let path = root(session)?.join(&identity.name);
    let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
        log_io(session, "No se pudo leer el archivo", &path, &error);
        UNAVAILABLE.to_string()
    })?;
    if !same_identity(&identity, &metadata) { return Err(UNAVAILABLE.into()); }
    // files_dir is private (0700) and only core writes it; replacement between the check
    // and unlink by another process is outside the protected threat model.
    std::fs::remove_file(&path).map_err(|error| {
        log_io(session, "No se pudo borrar el archivo", &path, &error);
        UNAVAILABLE.to_string()
    })?;
    session.state.browser_files.lock().unwrap().ids.remove(id);
    if let Ok(snapshot) = files_received(session) {
        crate::host::Session { state: &session.state, host: &*session.host }
            .publish("files-received-changed", snapshot);
    }
    Ok(())
}

fn outgoing_value(session: &crate::host::Session<'_>, mut value: Value) -> Value {
    if let Some(object) = value.as_object_mut() {
        let path = object.remove("path");
        if let Some(id) = path.as_ref().and_then(Value::as_str)
            .and_then(|path| path_id(session, std::path::Path::new(path))) {
            object.insert("path".into(), json!(id));
        }
    }
    value
}

pub fn files_outgoing(session: &OwnedSession) -> Result<Value, String> {
    entropy(session)?;
    let client = session.state.client.lock().unwrap().clone().ok_or("Sin conexión")?;
    let items = client.outgoing_snapshot().iter()
        .map(|item| outgoing_value(&session.view(), item.as_json())).collect::<Vec<_>>();
    Ok(json!(items))
}

pub fn begin_upload(session: &OwnedSession, name: &str, size: u64) -> Result<String, String> {
    begin_upload_at(session, name, size, Instant::now())
}
fn begin_upload_at(
    session: &OwnedSession, name: &str, size: u64, now: Instant,
) -> Result<String, String> {
    let random = entropy(session)?;
    if !nova_control_core::valid_file_size(size) { return Err("Archivo demasiado grande".into()); }
    let safe = files::sent_component(name);
    if !nova_control_core::valid_file_name(&safe) { return Err("Nombre inválido".into()); }
    let mut state = session.state.browser_files.lock().unwrap();
    state.expire(now, &mut session.state.picked_files.lock().unwrap(), session);
    if state.uploads.len() + state.finished.len() >= 8 {
        return Err("Demasiadas cargas pendientes".into());
    }
    if state.upload_dir.is_none() {
        let dirname = format!(".nova-upload-{}", hex(&random));
        let path = root(session)?.join(dirname);
        std::fs::create_dir(&path).map_err(|error| {
            log_io(session, "No se pudo iniciar la carga", &path, &error);
            "No se pudo iniciar la carga".to_string()
        })?;
        state.upload_dir = Some(path);
    }
    let token = hex(&session.host.random()
        .map_err(|_| "Aleatoriedad no disponible".to_string())?);
    if state.uploads.contains_key(&token) { return Err("No se pudo iniciar la carga".into()); }
    let dir = state.upload_dir.as_ref().unwrap().join(&token);
    std::fs::create_dir(&dir).map_err(|error| {
        log_io(session, "No se pudo iniciar la carga", &dir, &error);
        "No se pudo iniciar la carga".to_string()
    })?;
    let path = dir.join(safe);
    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)
        .map_err(|error| {
            log_io(session, "No se pudo iniciar la carga", &path, &error);
            "No se pudo iniciar la carga".to_string()
        })?;
    state.uploads.insert(token.clone(), Upload { path, file, size, written: 0, last: now });
    Ok(token)
}
fn hex(bytes: &[u8]) -> String { bytes.iter().map(|byte| format!("{byte:02x}")).collect() }

pub fn append_upload(
    session: &OwnedSession, token: &str, offset: u64, bytes: &[u8],
) -> Result<(), String> {
    append_upload_at(session, token, offset, bytes, Instant::now())
}
fn append_upload_at(
    session: &OwnedSession, token: &str, offset: u64, bytes: &[u8], now: Instant,
) -> Result<(), String> {
    entropy(session)?;
    let mut state = session.state.browser_files.lock().unwrap();
    state.expire(now, &mut session.state.picked_files.lock().unwrap(), session);
    let upload = state.uploads.get_mut(token).ok_or(UNAVAILABLE)?;
    if offset != upload.written || (bytes.len() as u64) > upload.size - upload.written {
        return Err("Tamaño o posición de carga inválidos".into());
    }
    if let Err(error) = upload.file.write_all(bytes) {
        let upload = state.uploads.remove(token).unwrap();
        drop(upload.file);
        let path = upload.path;
        drop(state);
        log_io(session, "No se pudo escribir la carga", &path, &error);
        remove_upload(session, &path);
        return Err("No se pudo escribir la carga".into());
    }
    upload.written += bytes.len() as u64;
    upload.last = now;
    Ok(())
}

pub fn finish_upload(session: &OwnedSession, token: &str) -> Result<(), String> {
    finish_upload_at(session, token, Instant::now())
}
pub fn finish_upload_info(session: &OwnedSession, token: &str) -> Result<Value, String> {
    let (name, size) = {
        let state = session.state.browser_files.lock().unwrap();
        let upload = state.uploads.get(token).ok_or(UNAVAILABLE)?;
        (upload.path.file_name().and_then(|name| name.to_str()).ok_or(UNAVAILABLE)?.to_owned(),
            upload.size)
    };
    finish_upload(session, token)?;
    Ok(json!({"token":token,"name":name,"size":size}))
}
fn finish_upload_at(session: &OwnedSession, token: &str, now: Instant) -> Result<(), String> {
    entropy(session)?;
    let mut state = session.state.browser_files.lock().unwrap();
    state.expire(now, &mut session.state.picked_files.lock().unwrap(), session);
    let upload = state.uploads.get(token).ok_or(UNAVAILABLE)?;
    if upload.written != upload.size { return Err("Carga incompleta".into()); }
    let upload = state.uploads.remove(token).unwrap();
    drop(upload.file);
    session.state.picked_files.lock().unwrap().insert(token.into(), upload.path.clone(), now);
    state.finished.insert(token.into(), (upload.path, now));
    Ok(())
}

#[derive(Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendArgs {
    pub token: Option<String>,
    pub to_kind: String,
    pub to_id: Option<String>,
    pub dest_path: Option<String>,
    pub conversation: Option<String>,
    pub session: Option<String>,
    pub note: Option<String>,
    pub upload_id: String,
}
pub type FileFuture<'a> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<String, String>> + Send + 'a>,
>;
pub trait FileClient: Send + Sync {
    fn send<'a>(&'a self, path: &'a std::path::Path, args: &'a SendArgs,
        progress: &'a (dyn Fn(u64, u64) + Send + Sync)) -> FileFuture<'a>;
}
impl FileClient for nova_control_core::ControlClient {
    fn send<'a>(&'a self, path: &'a std::path::Path, args: &'a SendArgs,
        progress: &'a (dyn Fn(u64, u64) + Send + Sync)) -> FileFuture<'a> {
        Box::pin(async move {
            let to = serde_json::from_value(json!({"kind":args.to_kind, "id":args.to_id}))
                .map_err(|error| format!("Destino inválido: {error}"))?;
            self.send_file(path, to, args.dest_path.clone(), args.conversation.clone(),
                args.session.clone(), args.note.clone(), progress).await
                .map_err(|error| error.to_string())
        })
    }
}
struct RemoveUpload<'a> { path: PathBuf, session: &'a OwnedSession }
impl Drop for RemoveUpload<'_> {
    fn drop(&mut self) { remove_upload(self.session, &self.path); }
}

pub(crate) async fn file_send(
    session: &OwnedSession, client: &dyn FileClient, args: SendArgs,
) -> Result<Value, String> {
    entropy(session)?;
    let (path, dir) = {
        let mut state = session.state.browser_files.lock().unwrap();
        let token = args.token.as_ref().ok_or("Elige el archivo de nuevo")?;
        if !state.finished.contains_key(token) { return Err("Elige el archivo de nuevo".into()); }
        let path = session.state.picked_files.lock().unwrap().take(token, Instant::now())
            .ok_or("Elige el archivo de nuevo")?;
        state.finished.remove(token);
        let dir = state.upload_dir.clone().ok_or("Elige el archivo de nuevo")?;
        (path, dir)
    };
    files::contained_file(&dir, &path).map_err(|error| {
        log_io(session, "No se pudo comprobar la carga", &path, &error);
        "Elige el archivo de nuevo".to_string()
    })?;
    let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
        log_io(session, "No se pudo leer la carga", &path, &error);
        "Elige el archivo de nuevo".to_string()
    })?;
    if !metadata.file_type().is_file() { return Err("Elige el archivo de nuevo".into()); }
    let _remove = RemoveUpload { path: path.clone(), session };
    let id = client.send(&path, &args, &|sent, total| {
        crate::host::Session { state: &session.state, host: &*session.host }.emit(
            "file-progress", json!({"upload_id":args.upload_id, "sent":sent, "total":total}));
    }).await.map_err(|error| {
        log_io(session, "No se pudo enviar el archivo", &path, &error);
        error
    })?;
    let image = matches!(path.extension().and_then(|s| s.to_str()).unwrap_or("")
        .to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp");
    let previewable = image && match std::fs::metadata(&path) {
        Ok(metadata) => metadata.is_file() && metadata.len() <= 20 * 1024 * 1024,
        Err(error) => {
            log_io(session, "No se pudo leer la carga", &path, &error);
            false
        }
    };
    let local_path = if previewable {
        let root = root(session)?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let result = match files::copy_sent_image(&root, &path, &id, &name) {
            Ok(path) => Some(path),
            Err(error) => {
                log_io(session, "No se pudo guardar la vista previa", &path, &error);
                None
            }
        };
        files::prune_previews(&root);
        result
    } else { None };
    Ok(json!({"transfer_id":id,"local_path":local_path}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{conversations::OwnedSession, host::{Bridge, Host}};
    use serde_json::{json, Value};
    use std::{path::PathBuf, sync::{Arc, atomic::{AtomicU64, Ordering}}};
    #[cfg(target_os = "linux")]
    use std::io::Read;

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("nova-browser-files-{}-{}",
                std::process::id(), std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) { std::fs::remove_dir_all(&self.0).unwrap(); }
    }
    struct FakeHost { dir: PathBuf, random: Arc<AtomicU64> }
    impl Host for FakeHost {
        fn emit(&self, _: &str, _: Value) {}
        fn emit_to(&self, _: &str, _: &str, _: Value) {}
        fn files_dir(&self) -> Result<PathBuf, String> { Ok(self.dir.clone()) }
        fn state_dir(&self) -> Result<PathBuf, String> { Ok(self.dir.join("state")) }
        fn random(&self) -> Result<[u8; 16], String> {
            Ok((self.random.fetch_add(1, Ordering::SeqCst) as u128).to_be_bytes())
        }
    }
    fn make_session(dir: PathBuf, random: Arc<AtomicU64>) -> Arc<OwnedSession> {
        Arc::new(OwnedSession { state: Arc::new(Bridge::default()),
            host: Arc::new(FakeHost { dir, random }), runtime: tokio::runtime::Handle::current() })
    }
    #[cfg(target_os = "linux")]
    struct FakeAttachment(PathBuf);
    #[cfg(target_os = "linux")]
    impl AttachmentClient for FakeAttachment {
        fn fetch<'a>(&'a self, path: &'a str, _: &'a std::path::Path) -> AttachmentFuture<'a> {
            assert_eq!(path, "attachments/chat/image.png");
            Box::pin(async move { Ok(self.0.clone()) })
        }
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn remote_attachment_identifier_returns_a_local_opaque_id() {
        let root = Scratch::new();
        let cache = root.0.join("cache");
        std::fs::create_dir(&cache).unwrap();
        let file = cache.join("image.png");
        std::fs::write(&file, b"image").unwrap();
        let session = make_session(root.0.clone(), Arc::new(AtomicU64::new(1)));
        let id = remote_attachment_preview(&session, &FakeAttachment(file),
            "attachments/chat/image.png").await.unwrap();
        assert_eq!(id.len(), 16);
        assert!(open_file(&session.state, &*session.host, &id).is_some());
        assert!(remote_attachment_preview(&session, &FakeAttachment(root.0.clone()),
            "../secret.png").await.is_err());
    }
    struct WallHost {
        dir: PathBuf,
        counter: AtomicU64,
        events: std::sync::Mutex<Vec<(String, Value)>>,
    }
    impl Host for WallHost {
        fn emit(&self, name: &str, value: Value) {
            self.events.lock().unwrap().push((name.into(), value));
        }
        fn emit_to(&self, _: &str, name: &str, value: Value) { self.emit(name, value); }
        fn files_dir(&self) -> Result<PathBuf, String> { Ok(self.dir.clone()) }
        fn state_dir(&self) -> Result<PathBuf, String> { Ok(self.dir.join("state")) }
        fn random(&self) -> Result<[u8; 16], String> {
            Ok((self.counter.fetch_add(1, Ordering::SeqCst) as u128).to_be_bytes())
        }
    }
    #[tokio::test]
    async fn wall_fails_closed_when_session_directories_are_unavailable() {
        struct MissingDirectories;
        impl Host for MissingDirectories {
            fn emit(&self, _: &str, _: Value) {}
            fn emit_to(&self, _: &str, _: &str, _: Value) {}
        }
        let session = OwnedSession { state: Arc::new(Bridge::default()),
            host: Arc::new(MissingDirectories), runtime: tokio::runtime::Handle::current() };
        assert_eq!(seal(&session.view(), json!({"error":"/private/path"})), Value::Null);
    }
    #[tokio::test]
    async fn browser_results_events_and_snapshot_never_leak_session_directory() {
        let scratch = Scratch::new();
        let dir = scratch.0.join("zq-secret-zq");
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("file.png");
        std::fs::write(&path, b"image").unwrap();
        let host = Arc::new(WallHost { dir, counter: AtomicU64::new(1),
            events: std::sync::Mutex::new(vec![]) });
        let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()),
            host: host.clone(), runtime: tokio::runtime::Handle::current() });
        let view = crate::host::Session { state: &session.state, host: &*session.host };
        let payload = json!({"path":path, "error":format!("failed {}",path.display()),
            "attachment":{"remote_path":"attachments/chat/image.png"}});
        for name in ["files-received-changed", "files-outgoing-changed", "file-progress"] {
            view.publish(name, payload.clone());
            view.emit(name, payload.clone());
        }
        assert!(!serde_json::to_string(&*host.events.lock().unwrap()).unwrap()
            .contains("zq-secret"));
        let snapshot = crate::commands::dispatch(session.clone(), "bridge_snapshot", &json!({}))
            .await.unwrap();
        assert!(!snapshot.to_string().contains("zq-secret"));
        let list = crate::commands::dispatch(session.clone(), "files_received", &json!({}))
            .await.unwrap();
        assert!(!list.to_string().contains("zq-secret"));
        for (command, args) in [
            ("files_outgoing", json!({})), ("files_targets", json!({})),
            ("files_sessions", json!({"node":"n"})),
            ("file_delete", json!({"path":"unknown"})),
            ("attachment_preview", json!({"path":"unknown"})),
            ("file_send", json!({"token":"bad", "toKind":"core", "uploadId":"x"})),
        ] {
            let result = crate::commands::dispatch(session.clone(), command, &args).await;
            assert!(result.is_err(), "{command}");
            assert!(!result.unwrap_err().contains("zq-secret"));
        }
    }
    #[tokio::test]
    async fn wall_seals_nested_answers_events_and_snapshots() {
        let scratch = Scratch::new();
        let dir = scratch.0.join("zq-secret-zq");
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("file.png");
        std::fs::write(&path, b"image").unwrap();
        let session = make_session(dir.clone(), Arc::new(AtomicU64::new(1)));
        let view = crate::host::Session { state: &session.state, host: &*session.host };
        let state = dir.join("state");
        std::fs::create_dir(&state).unwrap();
        let private = state.join("identity.pem");
        std::fs::write(&private, b"private").unwrap();
        let payload = json!({"path":path,"remote_path":"core/abc", "private":private, "error":
            format!("failed at {}",dir.display())});
        let result = seal(&view, payload.clone());
        assert_eq!(result["path"].as_str().unwrap().len(), 16);
        assert_eq!(result["remote_path"], "core/abc");
        assert_eq!(result["private"], "");
        assert_eq!(result["error"], "failed at …");
        assert!(!result.to_string().contains("zq-secret"));
        view.publish("files-outgoing-changed", payload);
        assert!(!session.state.snapshot.lock().unwrap().to_string().contains("zq-secret"));
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn ids_are_session_local_and_paths_never_leave_the_server() {
        let root = Scratch::new();
        std::fs::write(root.0.join("photo.png"), b"content").unwrap();
        let random = Arc::new(AtomicU64::new(1));
        let first = make_session(root.0.clone(), random.clone());
        let second = make_session(root.0.clone(), random);
        let a = crate::commands::dispatch(first.clone(), "files_received", &json!({}))
            .await.unwrap();
        let b = files_received(&second).unwrap();
        let id = a[0]["path"].as_str().unwrap();
        assert_eq!(id.len(), 16);
        assert_ne!(id, b[0]["path"].as_str().unwrap());
        assert!(!a.to_string().contains(&root.0.to_string_lossy().to_string()));
        for bad in ["../photo.png", "unknown", b[0]["path"].as_str().unwrap()] {
            assert!(open_file(&first.state, &*first.host, bad).is_none());
            assert!(attachment_preview(&first, bad).is_err());
            assert!(file_delete(&first, bad).is_err());
        }
        let mut opened = open_file(&first.state, &*first.host, id).unwrap();
        assert_eq!((opened.name.as_str(), opened.mime.as_str(), opened.length),
            ("photo.png", "image/png", 7));
        let mut bytes = vec![]; opened.file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"content");
        assert_eq!(crate::commands::dispatch(first.clone(), "attachment_preview", &json!({
            "path": id
        })).await.unwrap(), json!(id));
        crate::commands::dispatch(first.clone(), "file_delete", &json!({"path":id}))
            .await.unwrap();
        assert!(open_file(&first.state, &*first.host, id).is_none());
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn opaque_id_opens_the_same_session_file_and_rejects_paths() {
        let root = Scratch::new();
        let first = make_session(root.0.clone(), Arc::new(AtomicU64::new(1)));
        let second = make_session(root.0.clone(), Arc::new(AtomicU64::new(100)));
        std::fs::write(root.0.join("canción.txt"), b"content").unwrap();
        let files = files_received(&first).unwrap();
        let id = files[0]["path"].as_str().unwrap();
        let opened = open_file(&first.state, &*first.host, id).unwrap();
        assert_eq!((opened.name.as_str(), opened.mime.as_str(), opened.length),
            ("canción.txt", "text/plain", 7));
        for bad in ["../x", "/etc/passwd", "unknown"] {
            assert!(open_file(&first.state, &*first.host, bad).is_none());
        }
        assert!(open_file(&second.state, &*second.host, id).is_none());
        std::fs::create_dir(root.0.join("enviados")).unwrap();
        let sent = root.0.join("enviados/sent.png");
        std::fs::write(&sent, b"sent").unwrap();
        let outgoing = outgoing_value(&first.view(), json!({"path":sent}));
        let outgoing_id = outgoing["path"].as_str().unwrap();
        assert!(!outgoing.to_string().contains(&root.0.to_string_lossy().to_string()));
        assert_eq!(open_file(&first.state, &*first.host, outgoing_id).unwrap().length, 4);
        assert_eq!(attachment_preview(&first, outgoing_id).unwrap(), json!(outgoing_id));
        std::fs::rename(root.0.join("enviados"), root.0.join("moved")).unwrap();
        std::os::unix::fs::symlink(root.0.join("moved"), root.0.join("enviados")).unwrap();
        assert!(open_file(&first.state, &*first.host, outgoing_id).is_none());
        assert!(open_file(&first.state, &*first.host, "enviados").is_none());
        std::fs::remove_file(root.0.join("canción.txt")).unwrap();
        assert!(open_file(&first.state, &*first.host, id).is_none());
    }

    #[tokio::test]
    async fn missing_randomness_rejects_file_commands() {
        struct NoRandom;
        impl Host for NoRandom {
            fn emit(&self, _: &str, _: Value) {}
            fn emit_to(&self, _: &str, _: &str, _: Value) {}
            fn files_dir(&self) -> Result<PathBuf, String> { Ok("/__nova_test_files__".into()) }
            fn state_dir(&self) -> Result<PathBuf, String> { Ok("/__nova_test_state__".into()) }
        }
        let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()),
            host: Arc::new(NoRandom), runtime: tokio::runtime::Handle::current() });
        for (command, args) in [("files_received", json!({})), ("files_outgoing", json!({})),
            ("file_delete", json!({"path":"x"})), ("attachment_preview", json!({"path":"x"})),
            ("file_send", json!({"token":"x", "toKind":"core", "uploadId":"u"})),
            ("files_targets", json!({})), ("files_sessions", json!({"node":"n"}))] {
            assert_eq!(crate::commands::dispatch(session.clone(), command, &args)
                .await.unwrap_err(), "Aleatoriedad no disponible");
        }
    }
    struct RecordingHost {
        dir: PathBuf,
        counter: AtomicU64,
        events: std::sync::Mutex<Vec<Value>>,
    }
    impl Host for RecordingHost {
        fn emit(&self, event: &str, value: Value) {
            if event == "file-progress" { self.events.lock().unwrap().push(value); }
        }
        fn emit_to(&self, _: &str, _: &str, _: Value) {}
        fn files_dir(&self) -> Result<PathBuf, String> { Ok(self.dir.clone()) }
        fn state_dir(&self) -> Result<PathBuf, String> { Ok(self.dir.join("state")) }
        fn random(&self) -> Result<[u8; 16], String> {
            Ok((self.counter.fetch_add(1, Ordering::SeqCst) as u128).to_be_bytes())
        }
    }
    struct FakeTransfer(bool);
    impl FileClient for FakeTransfer {
        fn send<'a>(&'a self, path: &'a std::path::Path, _: &'a SendArgs,
            progress: &'a (dyn Fn(u64, u64) + Send + Sync)) -> FileFuture<'a> {
            Box::pin(async move {
                assert_eq!(std::fs::read(path).unwrap(), b"data");
                progress(2, 4);
                if self.0 { Ok("transfer-id".into()) } else { Err("failed".into()) }
            })
        }
    }
    #[tokio::test]
    async fn file_send_emits_progress_and_removes_upload_after_success_or_failure() {
        let root = Scratch::new();
        let host = Arc::new(RecordingHost { dir: root.0.clone(), counter: AtomicU64::new(1),
            events: std::sync::Mutex::new(vec![]) });
        let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()),
            host: host.clone(), runtime: tokio::runtime::Handle::current() });
        let args = SendArgs { token: Some(String::new()), to_kind: "core".into(), to_id: None,
            dest_path: None, conversation: None, session: None, note: None,
            upload_id: "upload".into() };
        for succeeds in [true, false] {
            let token = begin_upload(&session, "document.txt", 4).unwrap();
            append_upload(&session, &token, 0, b"data").unwrap();
            finish_upload(&session, &token).unwrap();
            let path = session.state.picked_files.lock().unwrap()
                .get(&token, Instant::now()).unwrap();
            let mut args = args.clone(); args.token = Some(token);
            let result = file_send(&session, &FakeTransfer(succeeds), args).await;
            if succeeds { assert_eq!(result.unwrap()["transfer_id"], "transfer-id"); }
            else { assert_eq!(result.unwrap_err(), "failed"); }
            assert!(!path.exists());
        }
        assert_eq!(*host.events.lock().unwrap(), vec![json!({"upload_id":"upload","sent":2,
            "total":4}), json!({"upload_id":"upload","sent":2,"total":4})]);
        let result = file_send(&session, &FakeTransfer(true), args).await;
        assert_eq!(result.unwrap_err(), "Elige el archivo de nuevo");
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn image_transfer_produces_an_openable_opaque_preview() {
        let root = Scratch::new();
        let host = Arc::new(RecordingHost { dir: root.0.clone(), counter: AtomicU64::new(1),
            events: std::sync::Mutex::new(vec![]) });
        let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()),
            host, runtime: tokio::runtime::Handle::current() });
        let token = begin_upload(&session, "image.png", 4).unwrap();
        append_upload(&session, &token, 0, b"data").unwrap();
        finish_upload(&session, &token).unwrap();
        let args = SendArgs { token: Some(token), to_kind: "core".into(), to_id: None,
            dest_path: None, conversation: None, session: None, note: None,
            upload_id: "upload".into() };
        let result = file_send(&session, &FakeTransfer(true), args).await.unwrap();
        let sealed = seal(&session.view(), result);
        let id = sealed["local_path"].as_str().unwrap();
        assert_eq!(id.len(), 16);
        assert!(!sealed.to_string().contains(&root.0.to_string_lossy().to_string()));
        let mut opened = open_file(&session.state, &*session.host, id).unwrap();
        let mut bytes = vec![]; opened.file.read_to_end(&mut bytes).unwrap();
        assert_eq!(opened.length, 4);
        assert_eq!(bytes, b"data");
    }
    #[tokio::test]
    async fn file_calls_remove_expired_uploads_even_when_offline() {
        let root = Scratch::new();
        let session = make_session(root.0.clone(), Arc::new(AtomicU64::new(1)));
        let token = begin_upload(&session, "pending.txt", 1).unwrap();
        let path = {
            let mut state = session.state.browser_files.lock().unwrap();
            let upload = state.uploads.get_mut(&token).unwrap();
            upload.last = Instant::now() - Duration::from_secs(601);
            upload.path.clone()
        };
        assert!(path.exists());
        assert_eq!(crate::commands::dispatch(session, "files_targets", &json!({})).await,
            Err("Sin conexión".into()));
        assert!(!path.exists());
    }
    #[tokio::test]
    async fn disk_log_keeps_original_error_without_local_path() {
        let root = Scratch::new();
        let session = make_session(root.0.clone(), Arc::new(AtomicU64::new(1)));
        let path = root.0.join("hidden.txt");
        let error = std::io::Error::other(format!("disk full at {}", path.display()));
        let message = sealed_view_io_message(&session.view(), "write failed", &path, &error);
        assert_eq!(message, "write failed: …: disk full at …");
        assert!(!message.contains(&root.0.to_string_lossy().to_string()));
    }
    #[tokio::test]
    async fn seal_keeps_text_around_multiple_and_quoted_paths() {
        let root = Scratch::new();
        let host = Arc::new(WallHost { dir: root.0.clone(), counter: AtomicU64::new(1),
            events: std::sync::Mutex::new(vec![]) });
        let session = OwnedSession { state: Arc::new(Bridge::default()), host,
            runtime: tokio::runtime::Handle::current() };
        let a = root.0.join("a");
        let b = root.0.join("b");
        let input = format!("before {} and {} after", a.display(), b.display());
        assert_eq!(seal(&session.view(), json!(input)), json!("before … and … after"));
        let input = format!("see \"{}\" now", a.display());
        assert_eq!(seal(&session.view(), json!(input)), json!("see \"…\" now"));
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn seal_chooses_the_more_specific_root() {
        struct RootHost { files: PathBuf, state: PathBuf, counter: AtomicU64 }
        impl Host for RootHost {
            fn emit(&self, _: &str, _: Value) {}
            fn emit_to(&self, _: &str, _: &str, _: Value) {}
            fn files_dir(&self) -> Result<PathBuf, String> { Ok(self.files.clone()) }
            fn state_dir(&self) -> Result<PathBuf, String> { Ok(self.state.clone()) }
            fn random(&self) -> Result<[u8; 16], String> {
                Ok((self.counter.fetch_add(1, Ordering::SeqCst) as u128).to_be_bytes())
            }
        }
        for nested_files in [true, false] {
            let root = Scratch::new();
            let nested = root.0.join("nested");
            std::fs::create_dir(&nested).unwrap();
            let (files, state) = if nested_files { (nested, root.0.clone()) }
                else { (root.0.clone(), nested) };
            let file = files.join("item.txt");
            std::fs::write(&file, b"data").unwrap();
            let state_file = state.join("secret.txt");
            std::fs::write(&state_file, b"secret").unwrap();
            let session = OwnedSession { state: Arc::new(Bridge::default()),
                host: Arc::new(RootHost { files, state, counter: AtomicU64::new(1) }),
                runtime: tokio::runtime::Handle::current() };
            let result = seal(&session.view(), json!({"file":file,"state":state_file}));
            assert_eq!(result["file"].as_str().unwrap().len(), 16);
            assert_eq!(result["state"], "");
        }
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn failed_write_discards_upload_and_file() {
        let root = Scratch::new();
        let session = make_session(root.0.clone(), Arc::new(AtomicU64::new(1)));
        let token = begin_upload(&session, "data.txt", 4).unwrap();
        let path = {
            let mut state = session.state.browser_files.lock().unwrap();
            let upload = state.uploads.get_mut(&token).unwrap();
            upload.file = std::fs::OpenOptions::new().write(true).open("/dev/full").unwrap();
            upload.path.clone()
        };
        assert!(append_upload(&session, &token, 0, b"data").is_err());
        assert!(!path.exists());
        assert!(append_upload(&session, &token, 0, b"data").is_err());
        assert!(finish_upload(&session, &token).is_err());
    }
    #[tokio::test]
    async fn expired_finished_upload_is_removed_even_when_randomness_fails() {
        struct FailingHost { dir: PathBuf, fail: std::sync::atomic::AtomicBool }
        impl Host for FailingHost {
            fn emit(&self, _: &str, _: Value) {}
            fn emit_to(&self, _: &str, _: &str, _: Value) {}
            fn files_dir(&self) -> Result<PathBuf, String> { Ok(self.dir.clone()) }
            fn state_dir(&self) -> Result<PathBuf, String> { Ok(self.dir.join("state")) }
            fn random(&self) -> Result<[u8; 16], String> {
                if self.fail.load(Ordering::SeqCst) { Err("failure".into()) }
                else { Ok([1; 16]) }
            }
        }
        let root = Scratch::new();
        let host = Arc::new(FailingHost { dir: root.0.clone(),
            fail: std::sync::atomic::AtomicBool::new(false) });
        let session = OwnedSession { state: Arc::new(Bridge::default()), host: host.clone(),
            runtime: tokio::runtime::Handle::current() };
        let token = begin_upload(&session, "x", 0).unwrap();
        finish_upload(&session, &token).unwrap();
        let path = {
            let mut state = session.state.browser_files.lock().unwrap();
            let item = state.finished.get_mut(&token).unwrap();
            item.1 = Instant::now() - Duration::from_secs(601);
            item.0.clone()
        };
        host.fail.store(true, Ordering::SeqCst);
        assert_eq!(begin_upload(&session, "next", 0).unwrap_err(), "Aleatoriedad no disponible");
        assert!(!path.exists());
        assert!(session.state.picked_files.lock().unwrap().get(&token, Instant::now()).is_none());
    }
    #[tokio::test]
    async fn finished_uploads_count_and_expire_with_their_tokens() {
        let root = Scratch::new();
        let session = make_session(root.0.clone(), Arc::new(AtomicU64::new(1)));
        let now = Instant::now();
        let mut saved = Vec::new();
        for _ in 0..8 {
            let token = begin_upload_at(&session, "x.txt", 1, now).unwrap();
            append_upload_at(&session, &token, 0, b"x", now).unwrap();
            finish_upload_at(&session, &token, now).unwrap();
            let path = session.state.picked_files.lock().unwrap().get(&token, now).unwrap();
            saved.push((token, path));
        }
        assert!(begin_upload_at(&session, "x.txt", 1, now).is_err());
        let later = now + Duration::from_secs(601);
        begin_upload_at(&session, "next.txt", 1, later).unwrap();
        for (token, path) in saved {
            assert!(!path.exists());
            assert!(session.state.picked_files.lock().unwrap().get(&token, later).is_none());
        }
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn first_file_call_removes_only_stale_upload_directories() {
        let root = Scratch::new();
        let stale = root.0.join(format!(".nova-upload-{}", "a".repeat(32)));
        let other = root.0.join(".nova-upload-not-ours");
        let target = root.0.join("target");
        for dir in [&stale, &other, &target] { std::fs::create_dir(dir).unwrap(); }
        std::fs::write(stale.join("partial"), b"x").unwrap();
        std::fs::write(target.join("keep"), b"safe").unwrap();
        std::os::unix::fs::symlink(&target, stale.join("nested-link")).unwrap();
        let link = root.0.join(format!(".nova-upload-{}", "b".repeat(32)));
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let regular = root.0.join(format!(".nova-upload-{}", "c".repeat(32)));
        std::fs::write(&regular, b"keep").unwrap();
        let upper = root.0.join(format!(".nova-upload-{}", "A".repeat(32)));
        std::fs::create_dir(&upper).unwrap();
        let session = make_session(root.0.clone(), Arc::new(AtomicU64::new(1)));
        files_received(&session).unwrap();
        assert!(!stale.exists());
        assert!(other.exists());
        assert_eq!(std::fs::read(target.join("keep")).unwrap(), b"safe");
        assert!(regular.exists());
        assert!(upper.exists());
        assert!(std::fs::symlink_metadata(link).unwrap().file_type().is_symlink());
        let outside_stale = target.join(format!(".nova-upload-{}", "d".repeat(32)));
        std::fs::create_dir(&outside_stale).unwrap();
        let root_link = root.0.join("root-link");
        std::os::unix::fs::symlink(&target, &root_link).unwrap();
        let aliased = make_session(root_link.clone(), Arc::new(AtomicU64::new(100)));
        assert!(initialize(&aliased).is_err());
        assert!(outside_stale.exists());
        let nested = target.join("nested");
        std::fs::create_dir(&nested).unwrap();
        let nested_stale = nested.join(format!(".nova-upload-{}", "e".repeat(32)));
        std::fs::create_dir(&nested_stale).unwrap();
        let aliased = make_session(root_link.join("nested"), Arc::new(AtomicU64::new(200)));
        assert!(initialize(&aliased).is_err());
        assert!(nested_stale.exists());
    }
    #[tokio::test]
    async fn uploads_enforce_limits_offsets_expiry_and_cleanup() {
        let root = Scratch::new();
        std::fs::write(root.0.join("received.txt"), b"keep").unwrap();
        let session = make_session(root.0.clone(), Arc::new(AtomicU64::new(1)));
        let now = std::time::Instant::now();
        let token = begin_upload_at(&session, "../a.txt", 4, now).unwrap();
        append_upload_at(&session, &token, 0, b"ab", now).unwrap();
        assert!(append_upload_at(&session, &token, 1, b"x", now).is_err());
        assert!(append_upload_at(&session, &token, 2, b"xyz", now).is_err());
        assert!(finish_upload_at(&session, &token, now).is_err());
        append_upload_at(&session, &token, 2, b"cd", now).unwrap();
        finish_upload_at(&session, &token, now).unwrap();
        let path = session.state.picked_files.lock().unwrap().get(&token, now).unwrap();
        assert_eq!(path.file_name().unwrap(), "_a.txt");
        assert_eq!(std::fs::read(&path).unwrap(), b"abcd");
        assert!(begin_upload_at(&session, "large", 100 * 1024 * 1024 + 1, now).is_err());
        for _ in 0..7 { begin_upload_at(&session, "x", 1, now).unwrap(); }
        assert!(begin_upload_at(&session, "x", 1, now).is_err());
        let later = now + std::time::Duration::from_secs(601);
        let next = begin_upload_at(&session, "x", 1, later).unwrap();
        assert!(append_upload_at(&session, &token, 0, b"x", later).is_err());
        assert!(append_upload_at(&session, "../bad", 0, b"x", later).is_err());
        assert!(finish_upload_at(&session, &next, later).is_err());
        drop(session);
        assert!(!path.exists());
        assert_eq!(std::fs::read(root.0.join("received.txt")).unwrap(), b"keep");
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn replaced_file_is_not_opened_or_deleted() {
        let root = Scratch::new();
        let path = root.0.join("real.txt");
        std::fs::write(&path, b"original").unwrap();
        let session = make_session(root.0.clone(), Arc::new(AtomicU64::new(1)));
        let list = files_received(&session).unwrap();
        let id = list[0]["path"].as_str().unwrap();
        std::fs::rename(&path, root.0.join("old.txt")).unwrap();
        std::fs::write(&path, b"replacement").unwrap();
        assert!(open_file(&session.state, &*session.host, id).is_none());
        assert!(file_delete(&session, id).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"replacement");
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn symlink_is_never_listed_or_opened() {
        let root = Scratch::new();
        std::fs::write(root.0.join("real.txt"), b"safe").unwrap();
        std::os::unix::fs::symlink(root.0.join("real.txt"), root.0.join("link.txt")).unwrap();
        let session = make_session(root.0.clone(), Arc::new(AtomicU64::new(1)));
        let list = files_received(&session).unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1);
        let id = list[0]["path"].as_str().unwrap();
        std::fs::remove_file(root.0.join("real.txt")).unwrap();
        std::os::unix::fs::symlink(root.0.join("link.txt"), root.0.join("real.txt")).unwrap();
        assert!(open_file(&session.state, &*session.host, id).is_none());
        assert!(file_delete(&session, id).is_err());
    }
}
