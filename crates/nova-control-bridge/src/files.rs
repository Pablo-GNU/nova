use nova_control_core::ReceivedFile;
use serde_json::{json, Value};
use std::{collections::HashSet, path::PathBuf, sync::Mutex};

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

pub fn prune_previews(root: &std::path::Path) {
    let _guard = PRUNE_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    prune_dir_set(&[root.join("enviados"), root.join("cache")], PREVIEW_MAX_BYTES, PREVIEW_MAX_AGE, std::time::SystemTime::now());
}

pub(crate) fn file_mime(path: &std::path::Path) -> &'static str {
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

pub fn received_snapshot(dir: &std::path::Path, snapshot: &[ReceivedFile]) -> Result<Value, String> {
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

pub(crate) fn sent_component(value: &str) -> String {
    let result: String = value.chars().map(|ch| if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { ch }).collect();
    let result = result.trim_matches(|ch| ch == ' ' || ch == '.');
    if result.is_empty() { "archivo".into() } else { result.to_owned() }
}

pub fn copy_sent_image(root: &std::path::Path, source: &std::path::Path, id: &str, name: &str) -> Result<PathBuf, String> {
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

pub fn contained_file(root: &std::path::Path, path: &std::path::Path) -> Result<PathBuf, String> {
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let target = path.canonicalize().map_err(|e| e.to_string())?;
    if !target.starts_with(root) || !target.is_file() || target.file_name().is_some_and(|name| is_partial_name(&name.to_string_lossy())) { return Err("Ruta fuera del directorio de archivos".into()); }
    Ok(target)
}

pub fn is_partial_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with(".nova-") && (name.ends_with(".novapart") || name.ends_with(".novapart.json"))
}

#[cfg(test)]
mod picked_file_tests {
    use super::is_partial_name;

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
    fn partial_names_require_receiver_prefix_and_suffix() {
        for name in [".nova-id.novapart", ".nova-id.novapart.json"] { assert!(is_partial_name(name), "{name}"); }
        for name in ["document.novapart", "document.novapart.json", ".nova-id.txt", "nova-id.novapart"] { assert!(!is_partial_name(name), "{name}"); }
    }
}

#[cfg(test)]
mod received_snapshot_tests {
    use super::received_snapshot;
    use serde_json::json;
    use std::{fs, path::PathBuf};

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "nova-received-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    .unwrap().as_nanos()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) { fs::remove_dir_all(&self.0).unwrap(); }
    }

    #[test]
    fn empty_and_missing_directory() {
        let root = Scratch::new();
        assert_eq!(received_snapshot(&root.0, &[]).unwrap(), json!([]));
        assert!(received_snapshot(&root.0.join("missing"), &[]).is_err());
    }

    #[test]
    fn sorted_files_exclude_partial_names_and_directories() {
        let root = Scratch::new();
        fs::write(root.0.join("z.unknown"), b"1234").unwrap();
        fs::write(root.0.join("a.PNG"), b"123").unwrap();
        fs::write(root.0.join(".nova-id.novapart"), b"partial").unwrap();
        fs::write(root.0.join(".nova-id.novapart.json"), b"partial").unwrap();
        fs::write(root.0.join("enviados"), b"hidden").unwrap();
        fs::write(root.0.join("cache"), b"hidden").unwrap();
        fs::create_dir(root.0.join("directory")).unwrap();
        let result = received_snapshot(&root.0, &[]).unwrap();
        let entries = result.as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["name"], "a.PNG");
        assert_eq!(entries[0]["size"], 3);
        assert_eq!(entries[0]["mime"], "image/png");
        assert_eq!(entries[1]["name"], "z.unknown");
        assert_eq!(entries[1]["size"], 4);
        assert_eq!(entries[1]["mime"], "application/octet-stream");
        assert_eq!(entries[0]["transfer_id"], json!(null));
        assert_eq!(entries[0]["from"], json!(null));
        assert_eq!(entries[0]["received_at"], entries[0]["mtime"]);
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_links_are_excluded() {
        let root = Scratch::new();
        fs::write(root.0.join("file.txt"), b"text").unwrap();
        std::os::unix::fs::symlink(root.0.join("file.txt"), root.0.join("link.txt"))
            .unwrap();
        let result = received_snapshot(&root.0, &[]).unwrap();
        assert_eq!(result.as_array().unwrap().len(), 1);
        assert_eq!(result[0]["name"], "file.txt");
    }
}
