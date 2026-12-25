use futures_util::StreamExt;
use nova_control_core::{ChatEvent, ConnState, ControlClient, Platform};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Instant,
};
use tauri::{Emitter, Manager};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_dialog::DialogExt;

#[tauri::command]
pub async fn attention_list(app: tauri::AppHandle) -> Result<Value, String> {
    let client = client(&app)?;
    #[cfg(mobile)]
    resync_conversation(&app, &client).await;
    let list = client.attention_list(false).await.map_err(|e| e.to_string())?;
    #[cfg(mobile)]
    update_tray(&app, list.counts.attention);
    Ok(json!(list))
}

#[tauri::command]
pub async fn attention_answer(app: tauri::AppHandle, attention_id: i64, value: String) -> Result<(), String> {
    client(&app)?.attention_answer(attention_id, value).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn desktop_answer(app: tauri::AppHandle, request_id: u64, accept: bool) -> Result<(), String> {
    client(&app)?.desktop_answer(request_id, accept).await.map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn desktop_dequeue(app: tauri::AppHandle, queue_id: u64) -> Result<(), String> {
    client(&app)?.desktop_dequeue(queue_id).await.map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn desktop_stop(app: tauri::AppHandle, node: Option<String>) -> Result<(), String> {
    client(&app)?.desktop_stop(node).await.map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn mcp_list(app: tauri::AppHandle) -> Result<Value, String> {
    Ok(json!(client(&app)?.mcp_list().await.map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn mcp_upsert(app: tauri::AppHandle, server: Value) -> Result<Value, String> {
    Ok(json!(client(&app)?.mcp_upsert(server).await.map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn mcp_delete(app: tauri::AppHandle, id: String) -> Result<Value, String> {
    Ok(json!(client(&app)?.mcp_delete(&id).await.map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn secret_list(app: tauri::AppHandle) -> Result<Value, String> {
    Ok(json!(client(&app)?.secret_list().await.map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn secret_upsert(app: tauri::AppHandle, create: bool, name: String, value: Option<String>, destinations: Vec<String>) -> Result<Value, String> {
    Ok(json!(client(&app)?.secret_upsert(create, name, value, destinations).await.map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn secret_delete(app: tauri::AppHandle, name: String) -> Result<Value, String> {
    Ok(json!(client(&app)?.secret_delete(&name).await.map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn mcp_test(app: tauri::AppHandle, id: String) -> Result<Value, String> {
    Ok(json!(client(&app)?.mcp_test(&id).await.map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn email_accounts(app: tauri::AppHandle) -> Result<Value, String> {
    Ok(json!(client(&app)?.email_accounts().await.map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn email_upsert(app: tauri::AppHandle, account: Value) -> Result<Value, String> {
    Ok(json!(client(&app)?.email_upsert(account).await.map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn email_delete(app: tauri::AppHandle, id: String) -> Result<Value, String> {
    Ok(json!(client(&app)?.email_delete(&id).await.map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn email_test(app: tauri::AppHandle, id: String) -> Result<Value, String> {
    Ok(json!(client(&app)?.email_test(&id).await.map_err(|e| e.to_string())?))
}

fn files_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(app.path().app_data_dir().map_err(|e| e.to_string())?.join("files"))
}

const PREVIEW_MAX_BYTES: u64 = 500 * 1024 * 1024;
const PREVIEW_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 60 * 60);
static PRUNE_LOCK: Mutex<()> = Mutex::new(());

fn prune_dir_set(dirs: &[PathBuf], max_bytes: u64, max_age: std::time::Duration, now: std::time::SystemTime) -> (usize, u64) {
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    for dir in dirs {
        if !std::fs::symlink_metadata(dir).map(|m| m.is_dir()).unwrap_or(false) { continue; }
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if !seen.insert(path.clone()) { continue; }
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
            if !meta.file_type().is_file() { continue; }
            let Ok(modified) = meta.modified() else { continue };
            files.push((modified, path, meta.len()));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut total: u64 = files.iter().fold(0u64, |sum, file| sum.saturating_add(file.2));
    let (mut removed, mut bytes) = (0, 0u64);
    for (modified, path, size) in files {
        let expired = now.duration_since(modified).map(|age| age > max_age).unwrap_or(false);
        if !expired && total <= max_bytes { continue; }
        if std::fs::symlink_metadata(&path).map(|m| m.file_type().is_file()).unwrap_or(false) && std::fs::remove_file(&path).is_ok() {
            removed += 1; bytes = bytes.saturating_add(size); total = total.saturating_sub(size);
        }
    }
    (removed, bytes)
}

fn prune_previews(root: &std::path::Path) {
    let _guard = PRUNE_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    prune_dir_set(&[root.join("enviados"), root.join("cache")], PREVIEW_MAX_BYTES, PREVIEW_MAX_AGE, std::time::SystemTime::now());
}

pub fn prune_previews_at_startup(app: &tauri::AppHandle) {
    if let Ok(root) = files_dir(app) { tauri::async_runtime::spawn_blocking(move || prune_previews(&root)); }
}

fn touch_preview(root: &std::path::Path, path: &std::path::Path) {
    let Some(parent) = path.parent() else { return };
    if parent != root.join("enviados") && parent != root.join("cache") { return; }
    if !std::fs::symlink_metadata(parent).map(|m| m.is_dir()).unwrap_or(false) || !std::fs::symlink_metadata(path).map(|m| m.file_type().is_file()).unwrap_or(false) { return; }
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::now()));
    }
}

fn file_mime(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "pdf" => "application/pdf", "png" => "image/png", "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif", "webp" => "image/webp", "svg" => "image/svg+xml",
        "txt" => "text/plain", "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel", "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint", "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
}

fn received_snapshot(app: &tauri::AppHandle) -> Result<Value, String> {
    let dir = files_dir(app)?;
    let snapshot = client(app).map(|c| c.received_files_snapshot()).unwrap_or_default();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&dir).map_err(|e| e.to_string())? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.to_string()),
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "enviados" || name == "cache" || is_partial_name(&name) { continue; }
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.to_string()),
        };
        if !meta.is_file() { continue; }
        let path = entry.path();
        let saved = snapshot.iter().find(|f| f.path == path);
        let modified = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or_default();
        files.push(json!({"name": name, "size": meta.len(), "path": path, "mime": saved.map(|f| f.mime.as_str()).unwrap_or_else(|| file_mime(&path)), "mtime": modified, "received_at": saved.map(|f| f.received_at).unwrap_or(modified), "transfer_id": saved.map(|f| &f.transfer_id), "from": saved.map(|f| &f.from)}));
    }
    files.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(json!(files))
}

const PICKED_FILE_TTL: std::time::Duration = std::time::Duration::from_secs(30 * 60);
const MAX_PICKED_FILES: usize = 64;

#[derive(Default)]
struct PickedFiles {
    files: HashMap<String, (PathBuf, Instant, u64)>,
    next_order: u64,
}
impl PickedFiles {
    fn expire(&mut self, now: Instant) {
        self.files.retain(|_, (_, picked, _)| now.saturating_duration_since(*picked) < PICKED_FILE_TTL);
    }
    fn insert(&mut self, token: String, path: PathBuf, now: Instant) {
        self.expire(now);
        if self.files.len() >= MAX_PICKED_FILES {
            if let Some(oldest) = self.files.iter().min_by_key(|(_, (_, _, order))| *order).map(|(token, _)| token.clone()) {
                self.files.remove(&oldest);
            }
        }
        let order = self.next_order;
        self.next_order += 1;
        self.files.insert(token, (path, now, order));
    }
    fn get(&mut self, token: &str, now: Instant) -> Option<PathBuf> {
        self.expire(now);
        self.files.get(token).map(|(path, _, _)| path.clone())
    }
}

#[tauri::command]
pub async fn files_pick(app: tauri::AppHandle) -> Result<Value, String> {
    let dialog_app = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || dialog_app.dialog().file().blocking_pick_files().unwrap_or_default())
        .await.map_err(|e| e.to_string())?;
    let state = app.state::<Bridge>();
    let mut result = Vec::new();
    for file in picked {
        let Ok(path) = file.into_path() else { continue };
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if !meta.is_file() { continue; }
        let Some(name) = path.file_name() else { continue };
        let name = name.to_string_lossy().into_owned();
        let token = state.next_file.fetch_add(1, Ordering::Relaxed).to_string();
        state.picked_files.lock().unwrap().insert(token.clone(), path, Instant::now());
        result.push(json!({"token":token,"name":name,"size":meta.len()}));
    }
    Ok(json!(result))
}

fn sent_component(value: &str) -> String {
    let result: String = value.chars().map(|ch| if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { ch }).collect();
    let result = result.trim_matches(|ch| ch == ' ' || ch == '.');
    if result.is_empty() { "archivo".into() } else { result.to_owned() }
}

fn copy_sent_image(root: &std::path::Path, source: &std::path::Path, id: &str, name: &str) -> Result<PathBuf, String> {
    let dir = root.join("enviados");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let safe_name = sent_component(name);
    let safe_path = std::path::Path::new(&safe_name);
    let stem = safe_path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = safe_path.extension().map(|value| format!(".{}", value.to_string_lossy())).unwrap_or_default();
    let input = std::fs::File::open(source).map_err(|e| e.to_string())?;
    let mut input = std::io::Read::take(input, 20 * 1024 * 1024 + 1);
    for index in 0u64.. {
        let suffix = if index == 0 { String::new() } else { format!(" ({index})") };
        let target = dir.join(format!("{}-{}{}{}", sent_component(id), stem, suffix, ext));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&target) {
            Ok(mut output) => {
                let copied = std::io::copy(&mut input, &mut output);
                drop(output);
                match copied {
                    Ok(size) if size <= 20 * 1024 * 1024 => return Ok(target),
                    result => {
                        let _ = std::fs::remove_file(&target);
                        return Err(match result { Ok(_) => "La imagen supera 20 MiB".into(), Err(error) => error.to_string() });
                    }
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.to_string()),
        }
    }
    unreachable!()
}

fn contained_file(root: &std::path::Path, path: &std::path::Path) -> Result<PathBuf, String> {
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let target = path.canonicalize().map_err(|e| e.to_string())?;
    if !target.starts_with(root) || !target.is_file() || target.file_name().is_some_and(|name| is_partial_name(&name.to_string_lossy())) { return Err("Ruta fuera del directorio de archivos".into()); }
    Ok(target)
}

#[tauri::command]
pub async fn file_send(app: tauri::AppHandle, token: Option<String>, to_kind: String, to_id: Option<String>, dest_path: Option<String>, conversation: Option<String>, session: Option<String>, note: Option<String>, upload_id: String) -> Result<Value, String> {
    let path = token.and_then(|token| app.state::<Bridge>().picked_files.lock().unwrap().get(&token, Instant::now())).ok_or("Elige el archivo de nuevo")?;
    let to = serde_json::from_value(json!({"kind":to_kind, "id":to_id})).map_err(|e| format!("Destino inválido: {e}"))?;
    let id = client(&app)?.send_file(&path, to, dest_path, conversation, session, note, |sent, total| {
        let _ = app.emit("file-progress", json!({"upload_id":upload_id, "sent":sent, "total":total}));
    }).await.map_err(|e| e.to_string())?;
    let image = matches!(path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp");
    let local_path = if image && std::fs::metadata(&path).map(|m| m.is_file() && m.len() <= 20 * 1024 * 1024).unwrap_or(false) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        match copy_sent_image(&files_dir(&app)?, &path, &id, &name) {
            Ok(path) => { prune_previews(&files_dir(&app)?); Some(path) },
            Err(error) => { eprintln!("No se pudo guardar la vista previa del archivo enviado: {error}"); None }
        }
    } else { None };
    Ok(json!({"transfer_id":id,"local_path":local_path}))
}

#[tauri::command]
pub async fn attachment_preview(app: tauri::AppHandle, path: String) -> Result<String, String> {
    let root = files_dir(&app)?;
    let local = std::path::Path::new(&path);
    if local.is_absolute() {
        let parent = local.parent().ok_or("Ruta de archivo no válida")?;
        if (parent != root.join("cache") && parent != root.join("enviados")) || !std::fs::symlink_metadata(parent).map(|m| m.is_dir()).unwrap_or(false) || !std::fs::symlink_metadata(local).map(|m| m.file_type().is_file()).unwrap_or(false) { return Err("Ruta de archivo no válida".into()); }
        touch_preview(&root, local);
        return Ok(path);
    }
    let cached = client(&app)?.attachment_cached(&path, &files_dir(&app)?.join("cache")).await.map_err(|e| e.to_string())?;
    touch_preview(&root, &cached);
    prune_previews(&root);
    cached.into_os_string().into_string().map_err(|_| "Ruta de archivo no válida".into())
}

#[tauri::command]
pub async fn file_save_as(app: tauri::AppHandle, path: String) -> Result<Option<PathBuf>, String> {
    let root = files_dir(&app)?;
    let source = contained_file(&root, std::path::Path::new(&path))?;
    touch_preview(&root, std::path::Path::new(&path));
    let name = source.file_name().unwrap_or_default().to_string_lossy().into_owned();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(destination) = app.dialog().file().set_title("Guardar como").set_file_name(&name).blocking_save_file() else { return Ok(None) };
        let destination = destination.into_path().map_err(|e| e.to_string())?;
        std::fs::copy(&source, &destination).map_err(|e| e.to_string())?;
        Ok(Some(destination))
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn files_targets(app: tauri::AppHandle) -> Result<Value, String> {
    Ok(json!(client(&app)?.file_targets().await.map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn files_sessions(app: tauri::AppHandle, node: String) -> Result<Value, String> {
    Ok(json!(client(&app)?.session_list(&node).await.map_err(|e| e.to_string())?.sessions))
}

#[tauri::command]
pub fn files_received(app: tauri::AppHandle) -> Result<Value, String> { received_snapshot(&app) }

#[tauri::command]
pub fn files_outgoing(app: tauri::AppHandle) -> Result<Value, String> {
    Ok(json!(client(&app)?.outgoing_snapshot().iter().map(|item| item.as_json()).collect::<Vec<_>>()))
}

fn is_partial_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with(".nova-") && (name.ends_with(".novapart") || name.ends_with(".novapart.json"))
}

#[cfg(test)]
mod picked_file_tests {
    use super::{is_partial_name, PickedFiles, MAX_PICKED_FILES, PICKED_FILE_TTL};
    use std::{path::PathBuf, time::{Duration, Instant}};

    #[test]
    fn sent_copy_sanitizes_and_avoids_overwrite() {
        let root = std::env::temp_dir().join(format!("nova-sent-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&root).unwrap();
        let source = root.join("foto.png"); std::fs::write(&source, b"image").unwrap();
        let first = super::copy_sent_image(&root, &source, "id/evil", "fo:to.png").unwrap();
        let second = super::copy_sent_image(&root, &source, "id/evil", "fo:to.png").unwrap();
        assert_eq!(first.file_name().unwrap(), "id_evil-fo_to.png");
        assert_eq!(second.file_name().unwrap(), "id_evil-fo_to (1).png");
        assert_eq!(std::fs::read(first).unwrap(), b"image");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn save_source_must_be_contained_regular_file() {
        let root = std::env::temp_dir().join(format!("nova-save-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let files = root.join("files"); std::fs::create_dir_all(&files).unwrap();
        let inside = files.join("ok.png"); let outside = root.join("outside.png");
        std::fs::write(&inside, b"in").unwrap(); std::fs::write(&outside, b"out").unwrap();
        assert_eq!(super::contained_file(&files, &inside).unwrap(), inside.canonicalize().unwrap());
        assert!(super::contained_file(&files, &outside).is_err());
        assert!(super::contained_file(&files, &files).is_err());
        #[cfg(unix)] { let link = files.join("link"); std::os::unix::fs::symlink(&outside, &link).unwrap(); assert!(super::contained_file(&files, &link).is_err()); }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn prune_age_and_combined_size_oldest_first() {
        use std::{fs, time::{Duration, SystemTime}};
        let root = std::env::temp_dir().join(format!("nova-prune-{}-{}", std::process::id(), SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let sent = root.join("enviados"); let cache = root.join("cache"); let other = root.join("other");
        for dir in [&sent, &cache, &other] { fs::create_dir_all(dir).unwrap(); }
        let now = SystemTime::now();
        let make = |path: &std::path::Path, age: u64| {
            fs::write(path, b"1234").unwrap();
            fs::OpenOptions::new().write(true).open(path).unwrap().set_times(fs::FileTimes::new().set_modified(now - Duration::from_secs(age))).unwrap();
        };
        make(&sent.join("expired"), 101); make(&sent.join("old"), 90); make(&cache.join("new"), 10); make(&other.join("untouched"), 200);
        fs::create_dir(sent.join("nested")).unwrap(); make(&sent.join("nested/file"), 200);
        #[cfg(unix)] std::os::unix::fs::symlink(other.join("untouched"), cache.join("link")).unwrap();
        let result = super::prune_dir_set(&[sent.clone(), cache.clone()], 4, Duration::from_secs(100), now);
        assert_eq!(result, (2, 8));
        assert!(!sent.join("expired").exists()); assert!(!sent.join("old").exists());
        assert!(cache.join("new").exists()); assert!(other.join("untouched").exists()); assert!(sent.join("nested/file").exists());
        #[cfg(unix)] assert!(fs::symlink_metadata(cache.join("link")).unwrap().file_type().is_symlink());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tokens_expire_and_oldest_is_evicted() {
        let now = Instant::now();
        let mut files = PickedFiles::default();
        for n in 0..=MAX_PICKED_FILES {
            files.insert(n.to_string(), PathBuf::from(n.to_string()), now);
        }
        assert_eq!(files.files.len(), MAX_PICKED_FILES);
        assert_eq!(files.get("0", now), None);
        assert_eq!(files.get("1", now + PICKED_FILE_TTL - Duration::from_secs(1)), Some(PathBuf::from("1")));
        assert_eq!(files.get("1", now), Some(PathBuf::from("1")));
        assert_eq!(files.get("1", now + PICKED_FILE_TTL), None);
        assert!(files.files.is_empty());
    }

    #[test]
    fn partial_names_require_receiver_prefix_and_suffix() {
        for name in [".nova-id.novapart", ".nova-id.novapart.json"] { assert!(is_partial_name(name), "{name}"); }
        for name in ["document.novapart", "document.novapart.json", ".nova-id.txt", "nova-id.novapart"] { assert!(!is_partial_name(name), "{name}"); }
    }
}

#[tauri::command]
pub fn file_delete(app: tauri::AppHandle, path: String) -> Result<(), String> {
    if std::path::Path::new(&path).file_name().is_some_and(|name| is_partial_name(&name.to_string_lossy())) { return Err("No se puede borrar una transferencia parcial".into()); }
    let root = files_dir(&app)?.canonicalize().map_err(|e| e.to_string())?;
    let target = std::path::Path::new(&path).canonicalize().map_err(|e| e.to_string())?;
    if !target.starts_with(&root) || !target.is_file() || target.file_name().is_some_and(|name| is_partial_name(&name.to_string_lossy())) { return Err("Ruta fuera del directorio de archivos".into()); }
    std::fs::remove_file(target).map_err(|e| e.to_string())?;
    match received_snapshot(&app) {
        Ok(snapshot) => publish(&app, "files-received-changed", snapshot),
        Err(error) => eprintln!("No se pudieron leer los archivos recibidos: {error}"),
    }
    Ok(())
}

#[tauri::command]
pub async fn schedule_list(app: tauri::AppHandle) -> Result<Value, String> {
    let mut result = json!(client(&app)?.schedule_list().await.map_err(|e| e.to_string())?);
    if let Ok(nova_control_core::Status::Paired { id, .. }) = state_dir().and_then(|dir| nova_control_core::status(&dir).map_err(|e| e.to_string())) {
        result["control_id"] = json!(id);
    }
    Ok(result)
}

#[tauri::command]
pub async fn schedule_upsert(app: tauri::AppHandle, task: Value) -> Result<Value, String> {
    Ok(json!(client(&app)?.schedule_upsert(task).await.map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn schedule_delete(app: tauri::AppHandle, id: String) -> Result<Value, String> {
    Ok(json!(client(&app)?.schedule_delete(&id).await.map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn schedule_enable(app: tauri::AppHandle, id: String, enabled: bool) -> Result<Value, String> {
    Ok(json!(client(&app)?.schedule_enable(&id, enabled).await.map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn schedule_run_now(app: tauri::AppHandle, id: String) -> Result<Value, String> {
    Ok(json!(client(&app)?.schedule_run_now(&id).await.map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn schedule_runs(app: tauri::AppHandle, id: String, limit: Option<u32>) -> Result<Value, String> {
    Ok(json!(client(&app)?.schedule_runs(&id, limit).await.map_err(|e| e.to_string())?))
}

#[tauri::command]
pub fn desktop_snapshot(app: tauri::AppHandle) -> Result<Value, String> {
    Ok(json!(client(&app)?.desktop_snapshot()))
}

#[tauri::command]
pub async fn attention_dismiss(app: tauri::AppHandle, attention_id: i64) -> Result<(), String> {
    let dismiss = true;
    client(&app)?.attention_resolve(attention_id, None, dismiss).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub fn settings_get() -> Result<Value, String> {
    let mut value = super::settings::get()?;
    let (alternative, error) = alternative_or_warning();
    value["core_alternative"] = json!(alternative);
    value["alternative_error"] = json!(error);
    Ok(value)
}

fn alternative_or_warning() -> (Option<String>, Option<String>) {
    match super::settings::core_alternative() {
        Ok(value) => (value, None),
        Err(error) => {
            eprintln!("No se pudo leer la dirección alternativa del core: {error}");
            (None, Some("No se pudo leer la dirección alternativa; guárdala de nuevo.".into()))
        }
    }
}

#[tauri::command]
pub fn settings_set_core_alternative(address: String) -> Result<(), String> {
    super::settings::set_core_alternative(address)
}

#[tauri::command]
pub fn settings_set_widget(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    super::set_widget(&app, enabled)
}

#[tauri::command]
pub fn settings_set_autostart(enabled: bool) -> Result<(), String> { super::settings::set_autostart(enabled) }

async fn sync_voice(client: &ControlClient, enabled: bool) -> Result<(), String> {
    super::settings::sync_result(client.set_voice(enabled).await)
}
#[tauri::command]
pub async fn settings_set_voice(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    super::settings::set_voice(enabled)?;
    #[cfg(target_os = "ios")]
    super::ios_audio::set_voice_enabled(enabled)?;
    if let Ok(client) = client(&app) {
        let connected = matches!(*client.connection_state().borrow(), ConnState::Connected);
        if connected { sync_voice(&client, enabled).await?; }
    }
    Ok(())
}

const UNCERTAIN_REASON: &str = "No se pudo confirmar la conversación activa. Elegí una conversación o iniciá una nueva antes de enviar mensajes.";

pub struct Bridge {
    snapshot: Mutex<Value>,
    client: Mutex<Option<Arc<ControlClient>>>,
    chats: Mutex<Chats>,
    next_chat: AtomicU64,
    next_file: AtomicU64,
    picked_files: Mutex<PickedFiles>,
    quiet: Mutex<super::quiet::QuietNow>,
    presence: Mutex<(Instant, Option<u64>)>,
    pairing_foreground: tokio::sync::Notify,
}
#[derive(Default)]
struct Chats {
    transcript: nova_control_app::Transcript,
    turns: nova_control_app::TurnTranscript,
    streams: HashMap<String, tokio::sync::oneshot::Sender<()>>,
    asks: HashMap<String, Vec<Value>>,
    resolved: HashSet<i64>,
    in_flight: HashSet<i64>,
    version: u64,
    choices: super::transcript::Choices,
    retained_pushes: Vec<Value>,
    history: Vec<Value>,
    conversation_id: Option<String>,
    conversation_revision: u64,
    mutation_in_progress: bool,
    history_watermark: Option<u64>,
    included_local: HashSet<u64>,
    conversation_uncertain: bool,
    gate: super::transcript::Gate,
}
impl Chats {
    fn add_event_messages(&self, value: &mut Value) {
        if self.version % 64 == 0 || !matches!(value["kind"].as_str(), Some("delta" | "tool" | "queued")) {
            value["messages"] = self.messages();
        }
    }
    fn begin_conversation(&mut self) -> bool {
        if !self.gate.start_mutation() { return false; }
        self.conversation_uncertain = true;
        self.mutation_in_progress = true;
        self.conversation_revision += 1;
        true
    }
    fn start_chat(&mut self) -> Result<(), &'static str> {
        if self.conversation_uncertain { return Err(UNCERTAIN_REASON); }
        if !self.gate.start_chat() { return Err("Hay una conversación en curso"); }
        Ok(())
    }
    fn resolve(&mut self, id: i64) {
        self.resolved.insert(id);
        for asks in self.asks.values_mut() {
            asks.retain(|ask| ask["attention_id"].as_i64() != Some(id));
        }
    }
    fn messages(&self) -> Value {
        let mut messages = json!(self.transcript.messages());
        messages.as_array_mut().unwrap().extend(self.turns.to_messages().into_iter().map(|message| json!(message)));
        if let Some(messages) = messages.as_array_mut() {
            for message in messages.iter_mut() {
                if message["origin"] == "push" {
                    if let Some(asks) = message["chat_id"].as_str().and_then(|id| self.asks.get(id))
                    {
                        message["asks"] = json!(asks);
                    }
                }
            }
            self.choices.insert_into(
                messages,
                |choice| json!({"role":"user", "origin":"choice", "text":choice, "lines":[]}),
            );
            let retained = self.retained_pushes.iter().filter_map(|message| {
                let mut message = message.clone();
                let asks = message["chat_id"].as_str().and_then(|id| self.asks.get(id))?;
                if asks.is_empty() { return None; }
                message["asks"] = json!(asks);
                Some(message)
            });
            messages.splice(0..0, retained);
            messages.splice(0..0, self.history.iter().cloned());
        }
        messages
    }
    fn apply_conversation(&mut self, result: &mut Value, switched: bool) -> Result<(), String> {
        let history = if switched {
            let items = result.get("messages").and_then(Value::as_array)
                .ok_or_else(|| "La conversación no incluye historial".to_string())?;
            items.iter().map(|message| {
                let role = message.get("role").and_then(Value::as_str)
                    .filter(|role| *role == "user" || *role == "assistant")
                    .ok_or_else(|| "Historial de conversación inválido".to_string())?;
                let text = message.get("text").and_then(Value::as_str)
                    .ok_or_else(|| "Historial de conversación inválido".to_string())?;
                Ok(json!({"role":role, "origin":"history", "text":text, "lines":[]}))
            }).collect::<Result<Vec<_>, String>>()?
        } else {
            Vec::new()
        };
        for (id, turn) in &self.turns.turns {
            if turn.local && !turn.finished { self.included_local.insert(*id); }
        }
        self.reset_transcript();
        self.history = history;
        self.conversation_id = result.get("id").and_then(Value::as_str).map(str::to_owned);
        self.conversation_revision += 1;
        self.history_watermark = None;
        result["messages"] = self.messages();
        result["transcript_version"] = json!(self.version);
        self.conversation_uncertain = false;
        Ok(())
    }
    fn apply_changed(&mut self, value: &Value) -> Result<(), String> {
        let mut result = value.clone();
        self.apply_conversation(&mut result, true)
    }
    fn apply_history(&mut self, value: &Value) -> Result<(), String> {
        let watermark = value.get("last_turn_id").and_then(Value::as_u64)
            .ok_or_else(|| "Historial de conversación inválido".to_string())?;
        let id = value.get("id").and_then(Value::as_str)
            .ok_or_else(|| "Historial de conversación inválido".to_string())?;
        let same = self.conversation_id.as_deref().is_none_or(|old| old == id);
        // Validate before touching live turns.
        let mut validated = Chats::default();
        validated.apply_changed(value)?;
        let mut turns = std::mem::take(&mut self.turns);
        for (id, turn) in &turns.turns {
            let terminal = matches!(turn.state, nova_control_app::TurnState::Done | nova_control_app::TurnState::Cancelled | nova_control_app::TurnState::Error);
            if turn.local && !turn.finished {
                if same && *id <= watermark && terminal {
                    self.included_local.remove(id);
                    self.gate.finish_chat();
                    self.streams.remove(&id.to_string());
                } else if !same {
                    self.included_local.insert(*id);
                }
            }
        }
        turns.turns.retain(|id, turn| same && (*id > watermark || (!turn.finished && matches!(turn.state, nova_control_app::TurnState::Queued | nova_control_app::TurnState::Running))));
        if let Some(running) = value.get("running_turn_id").and_then(Value::as_u64) {
            for (id, turn) in &mut turns.turns {
                if *id <= watermark && *id != running && matches!(turn.state, nova_control_app::TurnState::Running) {
                    turn.state = nova_control_app::TurnState::Done;
                    turn.position = None;
                    if turn.local && !turn.finished {
                        turn.finished = true;
                        self.included_local.remove(id);
                        self.gate.finish_chat();
                        self.streams.remove(&id.to_string());
                    }
                }
            }
        }
        self.apply_changed(value)?;
        self.turns = turns;
        self.history_watermark = Some(watermark);
        Ok(())
    }
    fn discard_included_turn(&self, id: u64) -> bool {
        self.history_watermark.is_some_and(|watermark| id <= watermark) && !self.turns.turns.contains_key(&id)
    }
    fn reset_transcript(&mut self) {
        self.retained_pushes = self.messages().as_array().unwrap().iter()
            .filter(|message| message["origin"] == "push"
                && message["asks"].as_array().is_some_and(|asks| !asks.is_empty()))
            .cloned().collect();
        self.transcript = Default::default();
        self.turns.reset();
        self.history.clear();
        self.choices = Default::default();
        self.version += 1;
    }
}
impl Default for Bridge {
    fn default() -> Self {
        Self {
            snapshot: Mutex::new(json!({"screen":"loading", "connection":"Conectando"})),
            client: Mutex::new(None),
            chats: Mutex::new(Chats::default()),
            next_chat: AtomicU64::new(1),
            next_file: AtomicU64::new(1),
            picked_files: Mutex::new(PickedFiles::default()),
            quiet: Mutex::new(super::quiet::QuietNow::default()),
            presence: Mutex::new((Instant::now(), None)),
            pairing_foreground: tokio::sync::Notify::new(),
        }
    }
}
fn publish(app: &tauri::AppHandle, event: &str, value: Value) {
    let state = app.state::<Bridge>();
    state.snapshot.lock().unwrap()[event] = value.clone();
    let _ = app.emit(event, value);
}
#[cfg(mobile)]
static MOBILE_STATE_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
#[cfg(mobile)]
pub(crate) fn init_state_dir(app: &tauri::AppHandle) -> tauri::Result<()> {
    let path = app.path().app_data_dir()?;
    let _ = MOBILE_STATE_DIR.set(path);
    Ok(())
}
#[cfg(mobile)]
pub(crate) fn state_dir() -> Result<PathBuf, String> {
    MOBILE_STATE_DIR.get().cloned().ok_or_else(|| "No se encuentra el directorio de estado".into())
}
#[cfg(desktop)]
pub(crate) fn state_dir() -> Result<PathBuf, String> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let xdg = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    nova_control_core::state_path(
        if cfg!(windows) {
            Platform::Windows
        } else {
            Platform::Other
        },
        local.as_deref(),
        xdg.as_deref(),
        home.as_deref(),
    )
    .ok_or_else(|| "No se encuentra el directorio de estado".into())
}
fn fail(app: &tauri::AppHandle, error: String) {
    publish(
        app,
        "conn-state",
        json!({"state":"Sin conexión", "reason":error}),
    );
}
async fn handle_broadcast_error<F, Fut>(error: tokio::sync::broadcast::error::RecvError, resync: F) -> bool
where F: FnOnce() -> Fut, Fut: std::future::Future<Output = ()> {
    match error {
        tokio::sync::broadcast::error::RecvError::Lagged(_) => { resync().await; true }
        tokio::sync::broadcast::error::RecvError::Closed => false,
    }
}

#[cfg(target_os = "ios")]
fn pairing_addresses(endpoint: &str) -> Option<(Option<String>, Option<String>)> {
    use std::net::{Ipv4Addr, SocketAddr};
    let port = endpoint.parse::<SocketAddr>().ok()?.port();
    let mut list = std::ptr::null_mut();
    // getifaddrs owns the linked list until freeifaddrs; every pointer is checked before use.
    let result = unsafe { libc::getifaddrs(&mut list) };
    if result != 0 { return None; }
    let mut addresses = Vec::new();
    let mut current = list;
    unsafe {
        while !current.is_null() {
            let item = &*current;
            if item.ifa_flags & libc::IFF_UP as u32 != 0 && !item.ifa_addr.is_null()
                && (*item.ifa_addr).sa_family as i32 == libc::AF_INET {
                let addr = &*(item.ifa_addr as *const libc::sockaddr_in);
                if !item.ifa_name.is_null() {
                    let name = std::ffi::CStr::from_ptr(item.ifa_name).to_string_lossy().into_owned();
                    addresses.push((name, Ipv4Addr::from(addr.sin_addr.s_addr.to_ne_bytes())));
                }
            }
            current = item.ifa_next;
        }
        if !list.is_null() { libc::freeifaddrs(list); }
    }
    Some((nova_control_app::pairing_ipv4(&addresses).map(|ip| format!("{ip}:{port}")),
        nova_control_app::tailscale_ipv4(&addresses).map(|ip| format!("{ip}:{port}"))))
}

fn pairing_payload(fingerprint: &str, endpoint: &str) -> Value {
    #[cfg(target_os = "ios")]
    {
        let (phone, tailscale) = pairing_addresses(endpoint).unwrap_or_default();
        json!({"active":true,"fingerprint":fingerprint,"endpoint":endpoint,"ios":true,"phone_endpoint":phone,"tailscale_endpoint":tailscale})
    }
    #[cfg(not(target_os = "ios"))]
    { json!({"active":true,"fingerprint":fingerprint,"endpoint":endpoint}) }
}

pub async fn start(app: tauri::AppHandle) {
    if let Err(e) = run(app.clone()).await {
        fail(&app, e);
    }
}
async fn run(app: tauri::AppHandle) -> Result<(), String> {
    let dir = state_dir()?;
    let status = nova_control_core::status(&dir).map_err(|e| e.to_string())?;
    if nova_control_app::screen_state(&status) == nova_control_app::ScreenState::Pairing {
        let settings = nova_control_app::settings(&dir)?;
        let id = nova_control_core::installation_id(&dir, std::env::consts::OS).map_err(|e| e.to_string())?;
        let state = app.state::<Bridge>();
        let dir_ref = dir.as_path();
        let id_ref = id.as_str();
        let listen = settings.listen;
        nova_control_core::retry_pairing(
            &state.pairing_foreground,
            || {
                let handle = app.clone();
                nova_control_core::pair(dir_ref, listen, id_ref, move |announcement| {
                    publish(&handle, "pairing", pairing_payload(&announcement.fingerprint, &announcement.endpoint));
                })
            },
            || publish(&app, "pairing", json!({"active":true})),
            |error| publish(&app, "pairing", json!({"active":true, "error":error.to_string()})),
        ).await;
    }
    publish(&app, "pairing", json!({"active":false}));
    let (alternative, _) = alternative_or_warning();
    let client = Arc::new(
        ControlClient::connect_with_config(&dir, nova_control_core::ClientConfig { alternative, files_dir: Some(files_dir(&app)?) })
            .await
            .map_err(|e| e.to_string())?,
    );
    let mut changes = client.subscribe_attention();
    let mut desktop = client.subscribe_desktop();
    let mut schedule = client.subscribe_schedule();
    let mut email = client.subscribe_email();
    let mut mcp = client.subscribe_mcp();
    let mut secrets = client.subscribe_secrets();
    let mut received = client.subscribe_received_files();
    let mut outgoing = client.subscribe_outgoing();
    let mut pushes = client.subscribe_chat_push();
    let mut turns = client.subscribe_turns();
    let mut conversations = client.subscribe_conversation();
    let mut settings = client.subscribe_settings();
    let mut styles = client.subscribe_style();
    let mut quiets = client.subscribe_quiet();
    let mut brain_models = client.subscribe_brain_model();
    let mut voice = client.subscribe_voice();
    let mut connection = client.connection_state();
    *app.state::<Bridge>().client.lock().unwrap() = Some(client.clone());
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut previous = HashSet::new();
        loop {
            let snapshot = desktop.borrow_and_update().clone();
            #[cfg(desktop)]
            for request in snapshot.pending.iter().filter(|request| !previous.contains(&request.request_id)) {
                super::show_main(&handle);
                let active = handle.state::<Bridge>().quiet.lock().unwrap().is_active(now_ms());
                if !active {
                    let body = format!("{} quiere controlar {}", request.controller, request.node);
                    let result = handle.notification().builder().title("Nova").body(&body).show();
                    if let Err(error) = result {
                        eprintln!("No se pudo mostrar la notificación: {error}");
                    }
                }
            }
            previous = snapshot.pending.iter().map(|request| request.request_id).collect::<HashSet<_>>();
            publish(&handle, "desktop-changed", json!(snapshot));
            if desktop.changed().await.is_err() { break; }
        }
    });
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            received.borrow_and_update();
            match received_snapshot(&handle) {
                Ok(snapshot) => publish(&handle, "files-received-changed", snapshot),
                Err(error) => eprintln!("No se pudieron leer los archivos recibidos: {error}"),
            }
            if received.changed().await.is_err() { break; }
        }
    });
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            publish(&handle, "files-outgoing-changed", json!(outgoing.borrow_and_update().iter().map(|item| item.as_json()).collect::<Vec<_>>()));
            if outgoing.changed().await.is_err() { break; }
        }
    });
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let snapshot = email.borrow_and_update().clone();
            publish(&handle, "email-changed", json!(snapshot));
            if email.changed().await.is_err() { break; }
        }
    });
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let snapshot = mcp.borrow_and_update().clone();
            publish(&handle, "mcp-changed", json!(snapshot));
            if mcp.changed().await.is_err() { break; }
        }
    });
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        // The default snapshot only means "not negotiated yet"; wait for a handshake.
        while secrets.changed().await.is_ok() {
            let snapshot = secrets.borrow_and_update().clone();
            publish(&handle, "secrets-changed", json!({ "supported": snapshot.supported, "secrets": snapshot.secrets }));
        }
    });
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let snapshot = schedule.borrow_and_update().clone();
            publish(&handle, "schedule-changed", json!(snapshot));
            if schedule.changed().await.is_err() { break; }
        }
    });
    let handle = app.clone();
    let voice_client = client.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match voice.recv().await {
                Ok(event) => super::voice::voice_event(&handle, &voice_client, event).await,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => super::voice::voice_desync(&handle, &voice_client).await,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    let handle = app.clone();
    let push_client = client.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match pushes.recv().await {
                Ok(push) => push_event(&handle, &push.chat_id, push.event, json!(push.asks)),
                Err(error) => if !handle_broadcast_error(error, || resync_conversation(&handle, &push_client)).await { break; },
            }
        }
    });
    let handle = app.clone();
    let turn_client = client.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match turns.recv().await {
                Ok(event) => turn_event(&handle, event),
                Err(error) => if !handle_broadcast_error(error, || resync_conversation(&handle, &turn_client)).await { break; },
            }
        }
    });
    let handle = app.clone();
    let conversation_client = client.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match conversations.recv().await {
                Ok(change) => {
                    let state = handle.state::<Bridge>();
                    let mut chats = state.chats.lock().unwrap();
                    if chats.apply_changed(&json!(change)).is_ok() {
                        let _ = handle.emit("conversation-sync", json!({"version":chats.version}));
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    resync_conversation(&handle, &conversation_client).await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    let handle = app.clone();
    let settings_client = client.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match settings.recv().await {
                Ok(change) => { let _ = handle.emit("persona-changed", json!({"persona": change.persona})); }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => resync_persona(&handle, &settings_client).await,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    let handle = app.clone();
    let style_client = client.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match styles.recv().await {
                Ok(change) => publish(&handle, "style-changed", json!(change)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => resync_style(&handle, &style_client).await,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    let handle = app.clone();
    let quiet_client = client.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match quiets.recv().await {
                Ok(change) => publish_quiet(&handle, json!(change.snapshot)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    resync_quiet(&handle, &quiet_client).await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match brain_models.recv().await {
                Ok(_) => notify_brain_refetch(&handle),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => notify_brain_refetch(&handle),
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    let handle = app.clone();
    let connected_client = client.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let current = connection.borrow().clone();
            let connected = matches!(current, ConnState::Connected);
            if matches!(current, ConnState::Offline { .. }) { super::voice::offline(&handle).await; }
            let payload = match current {
                ConnState::Connected => json!({"state":"Conectado"}),
                ConnState::Connecting => json!({"state":"Conectando"}),
                ConnState::Offline { reason } => json!({"state":"Sin conexión", "reason":reason}),
            };
            publish(&handle, "conn-state", payload);
            if connected {
                publish(&handle, "attention-refresh", json!({}));
                if let Ok(speak) = super::settings::voice() {
                    let _ = sync_voice(&connected_client, speak).await;
                }
                resync_conversation(&handle, &connected_client).await;
                resync_persona(&handle, &connected_client).await;
                resync_style(&handle, &connected_client).await;
                resync_quiet(&handle, &connected_client).await;
                notify_brain_refetch(&handle);
                if let Ok(list) = connected_client.attention_list(false).await {
                    update_tray(&handle, list.counts.attention);
                    publish(&handle, "attention-refresh", json!({}));
                }
            }
            if connection.changed().await.is_err() {
                break;
            }
        }
    });
    loop {
        match changes.recv().await {
            Ok(change) => {
                #[cfg(mobile)]
                let previous_count = MOBILE_PENDING.load(Ordering::SeqCst);
                if let Some(item) = &change.item {
                    if item.resolved_at.is_some() {
                        app.state::<Bridge>().chats.lock().unwrap().resolve(item.id);
                    }
                }
                update_tray(&app, change.counts.attention);
                #[cfg(mobile)]
                if change.counts.attention > previous_count {
                    if let Some(item) = &change.item {
                        if item.resolved_at.is_none() && !mobile_focused(&app) {
                            let now = now_ms();
                            let (summary, plan) = {
                                let state = app.state::<Bridge>();
                                let mut quiet = state.quiet.lock().unwrap();
                                let summary = quiet.take_summary(now);
                                let plan = quiet.plan(&item.session, now);
                                (summary, plan)
                            };
                            show_quiet_summary(&app, summary);
                            let builder = app.notification().builder()
                                .title("Nova")
                                .body(&item.title);
                            let result = match plan {
                                super::quiet::Plan::Show => Some(builder.show()),
                                super::quiet::Plan::ShowSilent => Some(builder.silent().show()),
                                super::quiet::Plan::Hold => None,
                            };
                            if let Some(Err(error)) = result {
                                eprintln!("No se pudo mostrar la notificación: {error}");
                            }
                        }
                    }
                }
                publish(&app, "attention-changed", json!(change));
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                if let Ok(list) = client.attention_list(false).await {
                    update_tray(&app, list.counts.attention);
                    publish(&app, "attention-refresh", json!({}));
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        }
    }
    Ok(())
}
async fn resync_persona(app: &tauri::AppHandle, client: &ControlClient) {
    if let Ok(persona) = client.settings_get().await {
        let _ = app.emit("persona-changed", json!({"persona": persona}));
    }
}
async fn resync_style(app: &tauri::AppHandle, client: &ControlClient) {
    if let Ok(avatar) = client.style_get().await {
        publish(app, "style-changed", json!({"avatar": avatar}));
    }
}
fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or_default()
}

#[cfg(mobile)]
fn show_quiet_summary(app: &tauri::AppHandle, summary: Option<String>) {
    if let Some(summary) = summary {
        if let Err(error) = app.notification().builder().title("Nova").body(&summary).show() {
            eprintln!("No se pudo mostrar la notificación: {error}");
        }
    }
}

fn publish_quiet(app: &tauri::AppHandle, snapshot: Value) {
    let state = app.state::<Bridge>();
    let mut quiet = state.quiet.lock().unwrap();
    quiet.update(
        snapshot["state"]["active"].as_bool().unwrap_or(false),
        snapshot["state"]["until_ms"].as_u64(),
    );
    #[cfg(mobile)]
    let summary = quiet.take_summary(now_ms());
    drop(quiet);
    #[cfg(mobile)]
    show_quiet_summary(app, summary);
    publish(app, "quiet-changed", json!({"snapshot": snapshot}));
}

async fn resync_quiet(app: &tauri::AppHandle, client: &ControlClient) {
    if let Ok(snapshot) = client.quiet_get().await {
        publish_quiet(app, json!(snapshot));
    }
}
fn notify_brain_refetch(app: &tauri::AppHandle) {
    // The UI refetches options and reports availability itself.
    let _ = app.emit("brain-model-changed", json!({}));
}
fn resync_backoff(attempt: usize) -> Option<u64> {
    // Three attempts: start immediately, then wait 250 ms and 1 s; no 4 s wait.
    [0, 250, 1000].get(attempt).copied()
}
async fn resync_conversation(app: &tauri::AppHandle, client: &ControlClient) {
    let revision = {
        let state = app.state::<Bridge>();
        let chats = state.chats.lock().unwrap();
        if chats.mutation_in_progress { return; }
        chats.conversation_revision
    };
    for attempt in 0..3 {
        let delay = resync_backoff(attempt).unwrap();
        if delay > 0 { tokio::time::sleep(std::time::Duration::from_millis(delay)).await; }
        {
            let state = app.state::<Bridge>();
            let chats = state.chats.lock().unwrap();
            if chats.mutation_in_progress || chats.conversation_revision != revision { return; }
        }
        let result = client.conversation_history().await.map(|history| json!(history)).map_err(|error| error.to_string());
        let state = app.state::<Bridge>();
        let mut chats = state.chats.lock().unwrap();
        if chats.mutation_in_progress || chats.conversation_revision != revision { return; }
        let result = result.and_then(|history| chats.apply_history(&history));
        match result {
            Ok(()) => {
                let _ = app.emit("conversation-sync", json!({"version":chats.version}));
                let _ = app.emit("conversation-uncertain", json!({"uncertain":false}));
                return;
            }
            Err(error) => eprintln!("conversation history resync attempt {} failed: {}", attempt + 1, error),
        }
        if attempt == 2 {
            chats.conversation_uncertain = true;
            let _ = app.emit("conversation-uncertain", json!({"uncertain":true, "reason":UNCERTAIN_REASON}));
        }
    }
}
#[cfg(mobile)]
static MOBILE_PENDING: AtomicU64 = AtomicU64::new(0);

#[cfg(mobile)]
fn mobile_focused(app: &tauri::AppHandle) -> bool {
    app.get_webview_window("main").and_then(|window| window.is_focused().ok()).unwrap_or(true)
}

fn update_tray(app: &tauri::AppHandle, count: u64) {
    #[cfg(mobile)]
    MOBILE_PENDING.store(count, Ordering::SeqCst);
    #[cfg(target_os = "ios")]
    if let Some(window) = app.get_webview_window("main") {
        if let Err(error) = window.set_badge_count(Some(count.min(i64::MAX as u64) as i64)) {
            eprintln!("No se pudo actualizar la insignia del icono: {error}");
        }
    }
    let (attention, tooltip) = nova_control_app::tray_state(count);
    super::set_pending_attention(app, attention);
    #[cfg(desktop)]
    if let Some(tray) = app.tray_by_id("main-tray") {
        let _ = tray.set_tooltip(Some(tooltip));
    }
}
pub(crate) fn client(app: &tauri::AppHandle) -> Result<Arc<ControlClient>, String> {
    app.state::<Bridge>()
        .client
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| "Sin conexión".into())
}
fn validate_persona(persona: &str) -> Result<(), String> {
    match persona {
        "gentleman" | "neutral" => Ok(()),
        _ => Err("Personalidad inválida. Elegí Gentleman o Neutral.".into()),
    }
}
#[tauri::command]
pub async fn persona_get(app: tauri::AppHandle) -> Result<String, String> {
    client(&app)?.settings_get().await.map_err(|error| error.to_string())
}
#[tauri::command]
pub async fn persona_set(app: tauri::AppHandle, persona: String) -> Result<String, String> {
    validate_persona(&persona)?;
    client(&app)?.settings_set(&persona).await.map_err(|error| error.to_string())
}
#[tauri::command]
pub async fn quiet_get(app: tauri::AppHandle) -> Result<Value, String> {
    client(&app)?.quiet_get().await.map(|snapshot| json!(snapshot))
        .map_err(|error| error.to_string())
}
#[tauri::command]
pub async fn quiet_set(app: tauri::AppHandle, targets: Value, on: bool) -> Result<Value, String> {
    let targets = serde_json::from_value(targets).map_err(|error| format!("{error}"))?;
    client(&app)?.quiet_set(targets, on).await.map(|snapshot| json!(snapshot))
        .map_err(|error| error.to_string())
}
#[tauri::command]
pub async fn quiet_schedule_save(app: tauri::AppHandle, schedule: Value) -> Result<Value, String> {
    let schedule = serde_json::from_value(schedule).map_err(|error| format!("{error}"))?;
    client(&app)?.quiet_schedule_save(schedule).await.map(|snapshot| json!(snapshot))
        .map_err(|error| error.to_string())
}
#[tauri::command]
pub async fn quiet_schedule_remove(app: tauri::AppHandle, id: String) -> Result<Value, String> {
    client(&app)?.quiet_schedule_remove(id).await.map(|snapshot| json!(snapshot))
        .map_err(|error| error.to_string())
}
#[tauri::command]
pub async fn style_get(app: tauri::AppHandle) -> Result<Value, String> {
    client(&app)?.style_get().await.map(|avatar| json!(avatar)).map_err(|error| error.to_string())
}
fn validate_style(avatar: &str) -> Result<(), String> {
    if matches!(avatar, "pablo" | "gentleman") { Ok(()) } else { Err("Avatar inválido".into()) }
}
#[tauri::command]
pub async fn style_set(app: tauri::AppHandle, avatar: String) -> Result<Value, String> {
    validate_style(&avatar)?;
    let avatar = serde_json::from_value(json!(avatar)).map_err(|error| format!("{error}"))?;
    client(&app)?.style_set(avatar).await.map(|avatar| json!(avatar)).map_err(|error| error.to_string())
}
fn validate_brain_model(provider: &str, model: &str, level: &str) -> Result<(), String> {
    if (provider.is_empty() && model.is_empty() && level == "off")
        || (!provider.is_empty() && !model.is_empty() && matches!(level, "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max")) {
        Ok(())
    } else { Err("Selección de cerebro inválida.".into()) }
}
fn brain_error(error: nova_control_core::ClientError) -> String {
    match error {
        nova_control_core::ClientError::Core { message, .. } => message,
        other => other.to_string(),
    }
}
#[tauri::command]
pub async fn brain_options_get(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    client(&app)?.brain_options_get().await.map(|options| json!(options)).map_err(brain_error)
}
#[tauri::command]
pub async fn brain_model_set(app: tauri::AppHandle, provider: String, model: String, level: String) -> Result<serde_json::Value, String> {
    validate_brain_model(&provider, &model, &level)?;
    client(&app)?.brain_model_set(&provider, &model, &level).await.map(|value| json!(value)).map_err(brain_error)
}
#[cfg(test)]
mod persona_tests {
    use super::{validate_persona, validate_brain_model, validate_style};
    #[test]
    fn accepts_only_supported_styles() {
        assert!(validate_style("pablo").is_ok());
        assert!(validate_style("gentleman").is_ok());
        for invalid in ["linux-1", "", "Gentleman"] {
            assert_eq!(validate_style(invalid).unwrap_err(), "Avatar inválido");
        }
    }
    #[test]
    fn validates_brain_selection() {
        assert!(validate_brain_model("", "", "off").is_ok());
        assert!(validate_brain_model("p", "m", "high").is_ok());
        for (p, m, l) in [("", "m", "off"), ("p", "", "off"), ("", "", "high"), ("p", "m", "bad")] {
            assert!(validate_brain_model(p, m, l).is_err());
        }
    }
    #[test]
    fn accepts_only_supported_personas() {
        assert!(validate_persona("gentleman").is_ok());
        assert!(validate_persona("neutral").is_ok());
        for invalid in ["gentle", "", "Gentleman", " neutral"] {
            assert_eq!(validate_persona(invalid).unwrap_err(), "Personalidad inválida. Elegí Gentleman o Neutral.");
        }
    }
}
#[tauri::command]
pub async fn conversation_list(
    app: tauri::AppHandle,
    cursor: Option<String>,
) -> Result<Value, String> {
    client(&app)?
        .conversation_list(cursor)
        .await
        .map_err(|error| error.to_string())
}

struct MutationGuard<'a> {
    bridge: &'a Bridge,
    app: tauri::AppHandle,
    client: Arc<ControlClient>,
}
impl Drop for MutationGuard<'_> {
    fn drop(&mut self) {
        {
            let mut chats = self.bridge.chats.lock().unwrap();
            chats.mutation_in_progress = false;
            chats.gate.finish_mutation();
        }
        let app = self.app.clone();
        let client = self.client.clone();
        tauri::async_runtime::spawn(async move { resync_conversation(&app, &client).await; });
    }
}

async fn conversation_mutation(app: tauri::AppHandle, id: Option<String>) -> Result<Value, String> {
    let client = client(&app)?;
    let state = app.state::<Bridge>();
    {
        let mut chats = state.chats.lock().unwrap();
        if !chats.begin_conversation() {
            return Err("Hay una conversación en curso".into());
        }
        let _ = app.emit("conversation-uncertain", json!({"uncertain":true, "reason":UNCERTAIN_REASON}));
    }
    let _guard = MutationGuard { bridge: &state, app: app.clone(), client: client.clone() };
    let switched = id.is_some();
    let mut result = match id {
        Some(id) => client.conversation_switch(id).await,
        None => client.conversation_new().await,
    }.map_err(|error| format!("{UNCERTAIN_REASON} ({error})"))?;
    let mut chats = state.chats.lock().unwrap();
    chats.apply_conversation(&mut result, switched)
        .map_err(|error| format!("{UNCERTAIN_REASON} ({error})"))?;
    let _ = app.emit("conversation-uncertain", json!({"uncertain":false}));
    Ok(result)
}

#[tauri::command]
pub async fn conversation_new(app: tauri::AppHandle) -> Result<Value, String> {
    conversation_mutation(app, None).await
}

#[tauri::command]
pub async fn conversation_switch(app: tauri::AppHandle, id: String) -> Result<Value, String> {
    conversation_mutation(app, Some(id)).await
}

#[tauri::command]
pub fn bridge_snapshot(app: tauri::AppHandle) -> Value {
    let state = app.state::<Bridge>();
    let mut snapshot = state.snapshot.lock().unwrap().clone();
    let chats = state.chats.lock().unwrap();
    snapshot["messages"] = chats.messages();
    snapshot["transcript_version"] = json!(chats.version);
    snapshot["conversation_uncertain"] = json!(chats.conversation_uncertain);
    snapshot["conversation_id"] = json!(chats.conversation_id);
    snapshot
}
fn turn_event(app: &tauri::AppHandle, event: nova_control_app::ControlTurnEvent) {
    use nova_control_app::ControlTurnEventKind as Kind;
    let state = app.state::<Bridge>();
    let mut chats = state.chats.lock().unwrap();
    let id = event.turn_id.to_string();
    if chats.discard_included_turn(event.turn_id) { return; }
    chats.turns.apply_event(&event);
    let terminal = matches!(event.kind, Kind::Final | Kind::Error | Kind::Cancelled);
    let turn = chats.turns.turns.get_mut(&event.turn_id).unwrap();
    if terminal && turn.local && !turn.finished {
        turn.finished = true;
        chats.gate.finish_chat();
        chats.streams.remove(&id);
    }
    chats.version += 1;
    let kind = match event.kind { Kind::Queued => "queued", Kind::User => "user", Kind::Started => "started", Kind::Delta => "delta", Kind::Tool => "tool", Kind::Final => "final", Kind::Error | Kind::Cancelled => "error" };
    let mut value = json!({"kind":kind, "chat_id":id, "version":chats.version, "text":event.text, "tool":event.tool, "aborted":event.aborted, "code":event.code, "message":event.message, "position":event.position});
    chats.add_event_messages(&mut value);
    if event.kind == Kind::Cancelled { value["code"] = json!("cancelled"); value["message"] = json!("cancelled"); }
    let _ = app.emit("chat-event", value);
}

fn chat_event(app: &tauri::AppHandle, id: &str, event: ChatEvent) -> bool {
    let state = app.state::<Bridge>();
    let mut chats = state.chats.lock().unwrap();
    let (mut value, done) = match &event {
        ChatEvent::Tool { name } => (json!({"kind":"tool", "tool":name}), false),
        ChatEvent::Delta { text } => (json!({"kind":"delta", "text":text}), false),
        ChatEvent::Final { text, aborted } => (
            json!({"kind":"final", "text":text, "aborted":aborted}),
            true,
        ),
        ChatEvent::Error { code, message } => (
            json!({"kind":"error", "code":code, "message":message}),
            true,
        ),
    };
    chats.transcript.apply(id, &event);
    if done {
        chats.streams.remove(id);
        chats.gate.finish_chat();
    }
    chats.version += 1;
    value["version"] = json!(chats.version);
    value["chat_id"] = json!(id);
    chats.add_event_messages(&mut value);
    let _ = app.emit("chat-event", value);
    done
}

fn own_turn_reply(app: &tauri::AppHandle, id: u64, event: ChatEvent) -> bool {
    let state = app.state::<Bridge>();
    let mut chats = state.chats.lock().unwrap();
    let done = matches!(event, ChatEvent::Final { .. } | ChatEvent::Error { .. });
    if chats.included_local.contains(&id) || chats.discard_included_turn(id) {
        if done && chats.included_local.remove(&id) { chats.gate.finish_chat(); chats.streams.remove(&id.to_string()); }
        return done;
    }
    let (kind, text, tool, aborted, code, message) = match &event {
        ChatEvent::Delta { text } => ("delta", Some(text), None, None, None, None),
        ChatEvent::Tool { name } => ("tool", None, Some(name), None, None, None),
        ChatEvent::Final { text, aborted } => ("final", Some(text), None, Some(*aborted), None, None),
        ChatEvent::Error { code, message } => ("error", None, None, None, Some(code), Some(message)),
    };
    let seen = chats.turns.turns.get(&id).is_some_and(|turn| turn.seen_events);
    chats.turns.apply_own_reply(id, &event);
    let turn = chats.turns.turns.get_mut(&id).unwrap();
    if done && !turn.finished {
        turn.finished = true;
        chats.gate.finish_chat();
    }
    if done { chats.streams.remove(&id.to_string()); }
    if !seen {
        chats.version += 1;
        let mut value = json!({"kind":kind,"chat_id":id.to_string(),"version":chats.version,"text":text,"tool":tool,"aborted":aborted,"code":code,"message":message});
        chats.add_event_messages(&mut value);
        let _ = app.emit("chat-event", value);
    }
    done
}

#[tauri::command]
pub async fn chat_send(app: tauri::AppHandle, text: String, attachments: Option<Vec<String>>) -> Result<String, String> {
    nova_control_app::validate_chat(&text).map_err(str::to_string)?;
    let client = client(&app)?;
    {
        let state = app.state::<Bridge>();
        state.chats.lock().unwrap().start_chat().map_err(str::to_string)?;
    }
    let mut stream = client.ask_with_attachments(&text, None, attachments.unwrap_or_default()).await;
    let first = stream.next().await;
    let (cancel, mut cancelled) = tokio::sync::oneshot::channel();
    let shared = first.as_ref().and_then(|reply| reply.turn_id);
    let id = {
        let state = app.state::<Bridge>();
        let mut chats = state.chats.lock().unwrap();
        let id = if let Some(id) = shared {
            chats.turns.register_local(id, &text);
            let turn = chats.turns.turns.get_mut(&id).unwrap();
            if matches!(turn.state, nova_control_app::TurnState::Done | nova_control_app::TurnState::Cancelled | nova_control_app::TurnState::Error) && !turn.finished {
                turn.finished = true;
                chats.gate.finish_chat();
            }
            id.to_string()
        } else {
            let id = state.next_chat.fetch_add(1, Ordering::Relaxed).to_string();
            chats.transcript.start(&id, &text);
            id
        };
        chats.streams.insert(id.clone(), cancel);
        id
    };
    let task_id = id.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        // The correlated acceptance is an empty delta; it only supplies the ID.
        let mut next = first.and_then(|reply| match reply {
            nova_control_core::ChatReply { turn_id: Some(_), event: ChatEvent::Delta { ref text } } if text.is_empty() => None,
            reply => Some(reply.event),
        });
        loop {
            let event = if let Some(event) = next.take() { Some(event) } else {
                tokio::select! {
                    reply = stream.next() => reply.map(|reply| reply.event),
                    _ = &mut cancelled => Some(ChatEvent::Error { code: "cancelled".into(), message: "cancelled".into() }),
                }
            }.unwrap_or_else(|| ChatEvent::Error { code: "offline".into(), message: "Conexión perdida".into() });
            let done = if let Some(id) = shared { own_turn_reply(&handle, id, event) } else { chat_event(&handle, &task_id, event) };
            if done { return; }
        }
    });
    Ok(id)
}

#[tauri::command]
pub async fn chat_cancel(app: tauri::AppHandle, chat_id: String) {
    let cancel = app.state::<Bridge>().chats.lock().unwrap().streams.remove(&chat_id);
    if let Some(cancel) = cancel { let _ = cancel.send(()); }
    if let (Ok(id), Ok(client)) = (chat_id.parse::<u64>(), client(&app)) {
        let _ = client.cancel_turn(id).await;
    }
}

fn push_event(app: &tauri::AppHandle, id: &str, event: ChatEvent, asks: Value) {
    let (mut value, final_text) = match &event {
        ChatEvent::Delta { text } => (json!({"kind":"delta", "text":text}), None),
        ChatEvent::Tool { name } => (json!({"kind":"tool", "tool":name}), None),
        ChatEvent::Final { text, aborted } => (
            json!({"kind":"final", "text":text, "aborted":aborted}),
            Some(text.clone()),
        ),
        ChatEvent::Error { code, message } => (
            json!({"kind":"error", "code":code, "message":message}),
            None,
        ),
    };
    let state = app.state::<Bridge>();
    let mut chats = state.chats.lock().unwrap();
    chats.retained_pushes.retain(|message| message["chat_id"].as_str() != Some(id));
    chats.transcript.apply_push(id, &event);
    if let Some(asks) = asks.as_array() {
        let asks: Vec<_> = asks
            .iter()
            .filter(|ask| {
                ask["attention_id"].as_i64().is_some_and(|id| {
                    !chats.resolved.contains(&id)
                        && !chats
                            .asks
                            .values()
                            .flatten()
                            .any(|existing| existing["attention_id"].as_i64() == Some(id))
                })
            })
            .cloned()
            .collect();
        if !asks.is_empty() {
            chats.asks.insert(id.to_owned(), asks);
        }
    }
    chats.version += 1;
    value["version"] = json!(chats.version);
    value["chat_id"] = json!(id);
    value["asks"] = json!(chats.asks.get(id));
    value["messages"] = chats.messages();
    #[cfg(desktop)]
    let (main_visible, main_minimized) = app.get_webview_window("main")
        .map(|window| (window.is_visible().ok(), window.is_minimized().unwrap_or(false)))
        .unwrap_or((None, false));
    #[cfg(desktop)]
    let (emit_avatar, notify) = super::tray::proactive_delivery(
        main_visible, main_minimized, super::WIDGET_ENABLED.load(Ordering::SeqCst));
    #[cfg(mobile)]
    let (emit_avatar, notify) = (false, false);
    let _ = app.emit_to("main", "nova-push", value.clone());
    if emit_avatar { let _ = app.emit_to("avatar", "nova-push", value); }
    drop(chats);
    #[cfg(mobile)]
    if final_text.is_some() { super::set_unseen(app); }
    if notify {
        if let Some(text) = final_text {
            super::set_unseen(app);
            let body = nova_control_app::notification_body(&text);
            if let Err(error) = app.notification().builder().title("Nova").body(body).show() {
                eprintln!("No se pudo mostrar la notificación: {error}");
            }
        }
    }
}

#[tauri::command]
pub async fn answer_ask(
    app: tauri::AppHandle,
    node: String,
    session: String,
    question_id: String,
    attention_id: i64,
    value: String,
) -> Result<(), String> {
    let client = client(&app)?;
    let state = app.state::<Bridge>();
    {
        let mut chats = state.chats.lock().unwrap();
        let valid = chats.asks.values().flatten().any(|ask| {
            ask["attention_id"].as_i64() == Some(attention_id)
                && ask["node"] == node
                && ask["session"] == session
                && ask["question_id"] == question_id
                && ask["answered"] != true
                && ask["options"]
                    .as_array()
                    .is_some_and(|options| options.iter().any(|option| option == &value))
        });
        if !valid || !chats.in_flight.insert(attention_id) {
            return Err("La pregunta ya no está disponible".into());
        }
    }
    let result = client
        .session_answer(
            &node,
            &session,
            &question_id,
            nova_control_core::Answer::Value(value.clone()),
        )
        .await
        .map_err(|e| e.to_string())
        .and_then(|result| {
            if result.ok {
                Ok(())
            } else {
                Err("La sesión no aceptó la respuesta".into())
            }
        });
    let mut chats = state.chats.lock().unwrap();
    chats.in_flight.remove(&attention_id);
    if result.is_ok() {
        let transcript_len = chats.transcript.messages().len() + chats.turns.to_messages().len();
        chats.choices.record(transcript_len, value.clone());
        chats.version += 1;
        for ask in chats
            .asks
            .values_mut()
            .flatten()
            .filter(|ask| ask["attention_id"].as_i64() == Some(attention_id))
        {
            ask["answered"] = json!(true);
            ask["choice"] = json!(value);
        }
    }
    result
}

#[tauri::command]
pub async fn resolve_ask(app: tauri::AppHandle, attention_id: i64) -> Result<(), String> {
    let client = client(&app)?;
    let state = app.state::<Bridge>();
    {
        let mut chats = state.chats.lock().unwrap();
        if !chats.asks.values().flatten().any(|ask| {
            ask["attention_id"].as_i64() == Some(attention_id) && ask["answered"] == true
        }) || !chats.in_flight.insert(attention_id)
        {
            return Err("La pregunta ya no está disponible".into());
        }
    }
    let result = client
        .attention_resolve(attention_id, None, false)
        .await
        .map_err(|e| e.to_string());
    let mut chats = state.chats.lock().unwrap();
    chats.in_flight.remove(&attention_id);
    if result.is_ok() {
        chats.resolve(attention_id);
        chats.version += 1;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_payloads_and_periodic_snapshots() {
        let mut chats = Chats::default();
        chats.version = 1;
        let mut delta = json!({"kind":"delta"});
        chats.add_event_messages(&mut delta);
        assert!(delta.get("messages").is_none());
        let mut final_event = json!({"kind":"final"});
        chats.add_event_messages(&mut final_event);
        assert!(final_event["messages"].is_array());
        for kind in ["queued", "tool"] {
            let mut value = json!({"kind":kind});
            chats.add_event_messages(&mut value);
            assert!(value.get("messages").is_none());
        }
        chats.version = 64;
        chats.add_event_messages(&mut delta);
        assert!(delta["messages"].is_array());
    }

    #[test]
    fn resync_attempt_schedule_is_bounded() {
        assert_eq!((0..4).map(resync_backoff).collect::<Vec<_>>(), vec![Some(0), Some(250), Some(1000), None]);
    }

    #[test]
    fn lagged_broadcast_requests_resync_and_closed_stops() {
        let count = std::cell::Cell::new(0);
        tauri::async_runtime::block_on(async {
            assert!(handle_broadcast_error(tokio::sync::broadcast::error::RecvError::Lagged(2), || async { count.set(count.get() + 1) }).await);
            assert_eq!(count.get(), 1);
            assert!(!handle_broadcast_error(tokio::sync::broadcast::error::RecvError::Closed, || async { count.set(count.get() + 1) }).await);
            assert_eq!(count.get(), 1);
        });
    }

    #[test]
    fn history_snapshot_discards_included_turns_and_keeps_newer() {
        let mut chats = Chats::default();
        for id in [4, 5, 6] {
            let event = serde_json::from_value(json!({"turn_id":id,"origin":"other","kind":"user","text":format!("turn {id}")})).unwrap();
            chats.turns.apply_event(&event);
            if id <= 5 {
                let final_event = serde_json::from_value(json!({"turn_id":id,"origin":"other","kind":"final","text":"done"})).unwrap();
                chats.turns.apply_event(&final_event);
            }
        }
        chats.apply_history(&json!({"id":"a","messages":[{"role":"user","text":"history"}],"last_turn_id":5})).unwrap();
        assert_eq!(chats.conversation_id.as_deref(), Some("a"));
        assert_eq!(chats.messages()[0]["text"], "history");
        assert_eq!(chats.turns.turns.keys().copied().collect::<Vec<_>>(), vec![6]);
        assert_eq!(chats.version, 1);
    }

    #[test]
    fn history_reconciles_remote_live_turns_against_running_id() {
        for (running, expected) in [(6, nova_control_app::TurnState::Done), (5, nova_control_app::TurnState::Running)] {
            let mut chats = Chats::default();
            for id in [5, 7] {
                let event = serde_json::from_value(json!({"turn_id":id,"origin":"other","kind":"started"})).unwrap();
                chats.turns.apply_event(&event);
            }
            chats.apply_history(&json!({"id":"a","messages":[],"last_turn_id":6,"running_turn_id":running})).unwrap();
            assert_eq!(chats.turns.turns[&5].state, expected);
            assert_eq!(chats.turns.turns[&7].state, nova_control_app::TurnState::Running);
        }
    }

    #[test]
    fn history_keeps_local_queued_turn_and_stream() {
        let mut chats = Chats::default();
        let started = serde_json::from_value(json!({"turn_id":5,"origin":"other","kind":"started"})).unwrap();
        chats.turns.apply_event(&started);
        chats.start_chat().unwrap();
        chats.turns.register_local(6, "queued");
        let queued = serde_json::from_value(json!({"turn_id":6,"origin":"local","kind":"queued","position":1})).unwrap();
        chats.turns.apply_event(&queued);
        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        chats.streams.insert("6".into(), sender);
        chats.apply_history(&json!({"id":"a","messages":[],"last_turn_id":6,"running_turn_id":5})).unwrap();
        assert_eq!(chats.turns.turns[&5].state, nova_control_app::TurnState::Running);
        assert_eq!(chats.turns.turns[&6].state, nova_control_app::TurnState::Queued);
        assert!(!chats.turns.turns[&6].finished);
        assert!(chats.streams.contains_key("6"));
        assert!(matches!(receiver.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
        assert!(!chats.begin_conversation());
    }

    #[test]
    fn partial_reconcile_clears_previously_included_local_before_late_reply() {
        let mut chats = Chats::default();
        assert!(chats.start_chat().is_ok());
        chats.turns.register_local(5, "local");
        chats.apply_changed(&json!({"id":"b","messages":[]})).unwrap();
        assert!(chats.included_local.contains(&5));
        // A delayed local registration can recreate a turn after the change.
        chats.turns.register_local(5, "local");
        chats.turns.turns.get_mut(&5).unwrap().state = nova_control_app::TurnState::Done;
        chats.apply_history(&json!({"id":"b","messages":[],"last_turn_id":5})).unwrap();
        assert!(!chats.included_local.contains(&5), "late reply must not release the same chat twice");
        assert!(chats.start_chat().is_ok());
        assert!(!chats.begin_conversation(), "the newly active chat must keep the gate closed");
    }

    #[test]
    fn history_finishes_lost_local_turn_once_and_removes_stream() {
        let mut chats = Chats::default();
        chats.start_chat().unwrap();
        chats.turns.register_local(5, "local");
        let event = serde_json::from_value(json!({"turn_id":5,"origin":"local","kind":"started"})).unwrap();
        chats.turns.apply_event(&event);
        let (sender, _receiver) = tokio::sync::oneshot::channel();
        chats.streams.insert("5".into(), sender);
        let snapshot = json!({"id":"a","messages":[],"last_turn_id":6,"running_turn_id":6});
        chats.apply_history(&snapshot).unwrap();
        assert_eq!(chats.turns.turns[&5].state, nova_control_app::TurnState::Done);
        assert!(chats.turns.turns[&5].finished);
        assert!(!chats.streams.contains_key("5"));
        chats.start_chat().unwrap();
        chats.apply_history(&snapshot).unwrap();
        assert!(!chats.begin_conversation());
    }

    #[test]
    fn history_preserves_live_turn_below_watermark_and_finishes_stale_local() {
        let mut chats = Chats::default();
        assert!(chats.start_chat().is_ok());
        chats.turns.register_local(5, "live");
        let started = serde_json::from_value(json!({"turn_id":5,"origin":"local","kind":"started"})).unwrap();
        chats.turns.apply_event(&started);
        assert!(chats.start_chat().is_ok());
        chats.turns.register_local(4, "stale");
        chats.turns.turns.get_mut(&4).unwrap().state = nova_control_app::TurnState::Done;
        let remote = serde_json::from_value(json!({"turn_id":3,"origin":"other","kind":"started"})).unwrap();
        chats.turns.apply_event(&remote);
        chats.apply_history(&json!({"id":"a","messages":[],"last_turn_id":5})).unwrap();
        assert!(chats.turns.turns.contains_key(&5));
        assert!(chats.turns.turns.contains_key(&3));
        assert!(!chats.discard_included_turn(3));
        assert!(!chats.included_local.contains(&5));
        assert!(!chats.turns.turns.contains_key(&4));
        assert!(!chats.included_local.contains(&4));
        assert!(!chats.discard_included_turn(5));
        assert!(chats.discard_included_turn(4));
        let delta = serde_json::from_value(json!({"turn_id":5,"origin":"local","kind":"delta","text":"more"})).unwrap();
        if !chats.discard_included_turn(5) { chats.turns.apply_event(&delta); }
        assert_eq!(chats.turns.turns[&5].assistant, "more");
        assert!(!chats.begin_conversation());
        chats.gate.finish_chat();
        assert!(chats.begin_conversation());
    }

    #[test]
    fn changed_push_replaces_id_history_and_turns() {
        let mut chats = Chats::default();
        chats.turns.register_local(1, "old");
        chats.apply_changed(&json!({"id":"b","messages":[{"role":"assistant","text":"new"}]})).unwrap();
        assert_eq!(chats.conversation_id.as_deref(), Some("b"));
        assert!(chats.turns.turns.is_empty());
        assert_eq!(chats.messages()[0]["text"], "new");
        assert_eq!(chats.version, 1);
    }

    #[test]
    fn uncertain_mutation_blocks_chat_until_confirmed_new_or_switch() {
        let mut chats = Chats::default();
        assert!(chats.begin_conversation());
        chats.gate.finish_mutation(); // lost acknowledgement / reconnect
        assert_eq!(chats.start_chat(), Err(UNCERTAIN_REASON));
        assert!(chats.begin_conversation());
        chats.apply_conversation(&mut json!({"id":"new"}), false).unwrap();
        chats.gate.finish_mutation();
        assert!(chats.start_chat().is_ok());
        chats.gate.finish_chat();
        assert!(chats.begin_conversation());
        assert!(chats.apply_conversation(&mut json!({"id":"old"}), true).is_err());
        chats.gate.finish_mutation();
        assert_eq!(chats.start_chat(), Err(UNCERTAIN_REASON));
        assert!(chats.begin_conversation());
        chats.apply_conversation(&mut json!({"id":"old","messages":[]}), true).unwrap();
        chats.gate.finish_mutation();
        assert!(chats.start_chat().is_ok());
    }

    #[test]
    fn switch_restores_history_across_new_and_later_snapshots() {
        let mut chats = Chats::default();
        chats.transcript.start("old", "old local turn");
        chats.transcript.apply_push("pending", &ChatEvent::Final { text: "question".into(), aborted: false });
        chats.asks.insert("pending".into(), vec![json!({"attention_id": 7})]);
        let history = json!([{"role":"user","text":"A question"}, {"role":"assistant","text":"A answer"}]);
        let mut switched = json!({"id":"A", "messages":history});
        chats.apply_conversation(&mut switched, true).unwrap();
        let a = switched["messages"].clone();
        assert_eq!(a[0]["role"], "user");
        assert_eq!(a[0]["text"], "A question");
        assert_eq!(a[1]["text"], "A answer");
        assert_eq!(a[2]["asks"][0]["attention_id"], 7);
        assert_eq!(chats.messages(), a);
        let mut new = json!({"id":"B"});
        chats.apply_conversation(&mut new, false).unwrap();
        assert_eq!(new["messages"].as_array().unwrap().len(), 1);
        assert_eq!(new["messages"][0]["asks"][0]["attention_id"], 7);
        chats.transcript.start("b", "B question");
        chats.transcript.apply("b", &ChatEvent::Final { text: "B answer".into(), aborted: false });
        let mut switched_again = json!({"id":"A", "messages":history});
        chats.apply_conversation(&mut switched_again, true).unwrap();
        assert_eq!(switched_again["messages"], a);
        chats.transcript.start("later", "later question");
        chats.transcript.apply("later", &ChatEvent::Final { text: "later answer".into(), aborted: false });
        let later = chats.messages();
        assert_eq!(later[0]["text"], "A question");
        assert_eq!(later[1]["text"], "A answer");
        assert_eq!(later[2]["asks"][0]["attention_id"], 7);
        assert_eq!(later[3]["text"], "later question");
        assert_eq!(later[4]["text"], "later answer");
        let version = chats.version;
        let mut missing = json!({"id":"A"});
        assert!(chats.apply_conversation(&mut missing, true).is_err());
        assert_eq!(chats.messages(), later);
        assert_eq!(chats.version, version);
        let mut malformed = json!({"id":"A", "messages":[{"role":"tool","text":"x"}]});
        assert!(chats.apply_conversation(&mut malformed, true).is_err());
        assert_eq!(chats.messages(), later);
        assert_eq!(chats.version, version);
    }

    #[test]
    fn switch_resets_shared_turns_and_preserves_history() {
        let mut chats = Chats::default();
        let event: nova_control_app::ControlTurnEvent = serde_json::from_value(json!({"turn_id": 9, "origin": "other", "kind": "user", "text": "old shared"})).unwrap();
        chats.turns.apply_event(&event);
        assert_eq!(chats.messages()[0]["text"], "old shared");
        let mut switched = json!({"id":"A", "messages":[{"role":"user","text":"history"}]});
        chats.apply_conversation(&mut switched, true).unwrap();
        assert_eq!(chats.messages().as_array().unwrap().len(), 1);
        assert_eq!(chats.messages()[0]["text"], "history");
        let mut later = event;
        later.turn_id = 10;
        later.text = Some("new shared".into());
        chats.turns.apply_event(&later);
        assert_eq!(chats.messages()[1]["text"], "new shared");
    }

    #[test]
    fn reset_keeps_only_pending_pushes_and_tracks_resolution() {
        let mut chats = Chats::default();
        chats.transcript.start("reply", "old chat");
        chats.choices.record(2, "old choice".into());
        chats.transcript.apply_push("pending", &ChatEvent::Final { text: "question".into(), aborted: false });
        chats.transcript.apply_push("done", &ChatEvent::Final { text: "old notification".into(), aborted: false });
        chats.asks.insert("pending".into(), vec![json!({"attention_id": 7})]);
        chats.version = 4;
        chats.reset_transcript();
        let messages = chats.messages();
        assert_eq!(messages.as_array().unwrap().len(), 1);
        assert_eq!(messages[0]["chat_id"], "pending");
        assert_eq!(messages[0]["asks"][0]["attention_id"], 7);
        assert_eq!(chats.version, 5);
        chats.reset_transcript();
        assert_eq!(chats.messages().as_array().unwrap().len(), 1);
        chats.resolve(7);
        assert_eq!(chats.messages(), json!([]));
    }
}

#[tauri::command]
pub async fn presence(app: tauri::AppHandle, active: bool, foreground: Option<bool>) -> Result<(), String> {
    if foreground.unwrap_or(false) {
        let state = app.state::<Bridge>();
        if state.snapshot.lock().unwrap()["pairing"]["active"] == true {
            state.pairing_foreground.notify_one();
        }
        return Ok(());
    }
    let client = client(&app)?;
    let state = app.state::<Bridge>();
    {
        let mut presence = state.presence.lock().unwrap();
        let now = presence.0.elapsed().as_millis().min(u64::MAX as u128) as u64;
        if !nova_control_app::should_send(now, presence.1, active) {
            return Ok(());
        }
        if active {
            presence.1 = Some(now);
        }
    }
    client.presence(active).await;
    Ok(())
}
