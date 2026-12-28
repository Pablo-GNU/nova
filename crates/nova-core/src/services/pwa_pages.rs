use std::{collections::HashMap, path::Path};
use hyper::body::Bytes;

pub struct Page { pub kind: &'static str, pub body: Bytes, pub etag: String }
pub struct Pages { files: HashMap<String, Page> }
#[derive(Debug)]
pub enum PagesError { Missing, Unsafe(&'static str), Invalid(&'static str), Io }
impl std::fmt::Display for PagesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => write!(f, "missing directory or file"),
            Self::Unsafe(reason) => write!(f, "unsafe {reason}"),
            Self::Invalid(reason) => write!(f, "invalid {reason}"),
            Self::Io => write!(f, "I/O error"),
        }
    }
}
impl Pages {
    pub fn load(dir: &Path) -> Result<Self, PagesError> {
        #[cfg(unix)] { load_unix(dir) }
        #[cfg(not(unix))] { let _ = dir; Err(PagesError::Unsafe("unsupported")) }
    }
    pub fn get(&self, path: &str) -> Option<&Page> {
        self.files.get(if path == "/" { "/index.html" } else { path })
    }
    pub fn len(&self) -> usize { self.files.len() }
}

#[cfg(unix)]
fn load_unix(dir: &Path) -> Result<Pages, PagesError> {
    use std::{io::Read, os::{fd::{AsFd, OwnedFd}, unix::fs::MetadataExt}};
    use rustix::fs::{self, Mode, OFlags};
    use sha2::{Digest, Sha256};

    const DIR: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC);
    fn error(error: rustix::io::Errno) -> PagesError {
        match error {
            rustix::io::Errno::NOENT => PagesError::Missing,
            rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR => PagesError::Unsafe("link"),
            _ => PagesError::Io,
        }
    }
    fn checked(fd: &impl AsFd, directory: bool) -> Result<(), PagesError> {
        let copy = rustix::io::fcntl_dupfd_cloexec(fd, 0).map_err(|_| PagesError::Io)?;
        let meta = std::fs::File::from(copy).metadata().map_err(|_| PagesError::Io)?;
        if if directory { !meta.is_dir() } else { !meta.is_file() } {
            return Err(PagesError::Unsafe("file type"));
        }
        if meta.mode() & 0o022 != 0
            || (meta.uid() != 0 && meta.uid() != rustix::process::geteuid().as_raw()) {
            return Err(PagesError::Unsafe("permissions"));
        }
        Ok(())
    }
    fn read_file(root: &OwnedFd, path: &str, limit: u64) -> Result<Vec<u8>, PagesError> {
        let mut parts = path.split('/').peekable();
        let mut parent = rustix::io::fcntl_dupfd_cloexec(root, 0).map_err(|_| PagesError::Io)?;
        while let Some(part) = parts.next() {
            if parts.peek().is_some() {
                parent = fs::openat(&parent, part, DIR, Mode::empty()).map_err(error)?;
                checked(&parent, true)?;
            } else {
                let fd = fs::openat(&parent, part, OFlags::RDONLY | OFlags::NOFOLLOW
                    | OFlags::CLOEXEC | OFlags::NONBLOCK, Mode::empty()).map_err(error)?;
                checked(&fd, false)?;
                let file = std::fs::File::from(fd);
                if file.metadata().map_err(|_| PagesError::Io)?.len() > limit {
                    return Err(PagesError::Invalid("file too large"));
                }
                let mut bytes = Vec::new();
                file.take(limit + 1).read_to_end(&mut bytes).map_err(|_| PagesError::Io)?;
                if bytes.len() as u64 > limit { return Err(PagesError::Invalid("file too large")); }
                return Ok(bytes);
            }
        }
        Err(PagesError::Invalid("path"))
    }
    #[derive(serde::Deserialize)]
    struct Entry { path: String, file: String, #[serde(rename = "type")] kind: String }
    let root = fs::open(dir, DIR, Mode::empty()).map_err(error)?;
    checked(&root, true)?;
    let manifest = read_file(&root, "files.json", 256 * 1024)?;
    let entries: Vec<Entry> = serde_json::from_slice(&manifest)
        .map_err(|_| PagesError::Invalid("manifest"))?;
    if entries.len() > 200 { return Err(PagesError::Invalid("too many files")); }
    let mut files = HashMap::new();
    let mut total = 0usize;
    for entry in entries {
        let name = entry.path.strip_prefix('/').ok_or(PagesError::Invalid("path"))?;
        if name != entry.file || name.split('/').any(|part| part.is_empty() || part == "."
            || part == ".." || !part.bytes().all(|b| b.is_ascii_alphanumeric()
                || matches!(b, b'.' | b'_' | b'-'))) {
            return Err(PagesError::Invalid("path"));
        }
        if entry.path.starts_with("/api/") || matches!(entry.path.as_str(), "/sw.js"
            | "/manifest.webmanifest" | "/icon-192.png" | "/icon-512.png"
            | "/apple-touch-icon.png") {
            return Err(PagesError::Invalid("reserved path"));
        }
        let kind = match name.rsplit_once('.').map(|(_, ext)| ext) {
            Some("html") => "text/html; charset=utf-8",
            Some("css") => "text/css; charset=utf-8",
            Some("js") => "text/javascript; charset=utf-8",
            Some("png") => "image/png",
            Some("svg") => "image/svg+xml",
            Some("webp") => "image/webp",
            Some("woff2") => "font/woff2",
            Some("json") => "application/json",
            _ => return Err(PagesError::Invalid("type")),
        };
        if entry.kind != kind { return Err(PagesError::Invalid("type")); }
        if files.contains_key(&entry.path) { return Err(PagesError::Invalid("duplicate path")); }
        let body = read_file(&root, name, 8 * 1024 * 1024)?;
        total += body.len();
        if total > 32 * 1024 * 1024 { return Err(PagesError::Invalid("total size")); }
        let digest = Sha256::digest(&body);
        let etag = format!("\"{}\"", digest[..16].iter().map(|b| format!("{b:02x}"))
            .collect::<String>());
        files.insert(entry.path, Page { kind, body: Bytes::from(body), etag });
    }
    if !files.contains_key("/index.html") { return Err(PagesError::Invalid("missing index")); }
    Ok(Pages { files })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::{symlink, PermissionsExt}};
    use serde_json::json;

    fn entry(path: &str, file: &str, kind: &str) -> serde_json::Value {
        json!({"path": path, "file": file, "type": kind})
    }
    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("index.html"), b"same").unwrap();
        fs::write(dir.path().join("app.js"), b"same").unwrap();
        manifest(dir.path(), json!([
            entry("/index.html", "index.html", "text/html; charset=utf-8"),
            entry("/app.js", "app.js", "text/javascript; charset=utf-8")
        ]));
        dir
    }
    fn manifest(dir: &Path, value: serde_json::Value) {
        fs::write(dir.join("files.json"), value.to_string()).unwrap();
    }
    #[test]
    fn good_and_exact() {
        let dir = fixture();
        fs::write(dir.path().join("unlisted.js"), b"unused").unwrap();
        let pages = Pages::load(dir.path()).ok().expect("load");
        assert_eq!(pages.len(), 2);
        assert_eq!(pages.get("/").unwrap().body, &b"same"[..]);
        assert_eq!(pages.get("/").unwrap().etag, pages.get("/app.js").unwrap().etag);
        assert_eq!(pages.get("/").unwrap().etag, "\"0967115f2813a3541eaef77de9d9d577\"");
        for path in ["/app.js/", "/APP.js", "/app.js?x", "/unlisted.js"] {
            assert!(pages.get(path).is_none(), "{path}");
        }
    }
    #[test]
    fn bad_manifests() {
        let dir = fixture();
        for value in [json!({}), json!([{}]), json!([entry("x", "x", "image/png")]),
            json!([entry("/a//b.js", "a//b.js", "text/javascript; charset=utf-8")]),
            json!([entry("/../a.js", "../a.js", "text/javascript; charset=utf-8")]),
            json!([entry("/./a.js", "./a.js", "text/javascript; charset=utf-8")]),
            json!([entry("/a?.js", "a?.js", "text/javascript; charset=utf-8")]),
            json!([entry("/a.js", "b.js", "text/javascript; charset=utf-8")]),
            json!([entry("/a.js", "a.js", "image/png")]),
            json!([entry("/a.js", "a.js", "unknown")]),
            json!(vec![entry("/a.js", "a.js", "text/javascript; charset=utf-8"); 201]),
            json!([entry("/a.js", "a.js", "text/javascript; charset=utf-8"),
                entry("/a.js", "a.js", "text/javascript; charset=utf-8")]),
        ] {
            manifest(dir.path(), value.clone());
            assert!(Pages::load(dir.path()).is_err(), "{value}");
        }
        fs::write(dir.path().join("files.json"), vec![b' '; 256 * 1024 + 1]).unwrap();
        assert!(Pages::load(dir.path()).is_err());
    }
    #[test]
    fn reserved_and_missing_index() {
        let dir = fixture();
        for path in ["/api/x.js", "/sw.js", "/manifest.webmanifest", "/icon-192.png",
            "/icon-512.png", "/apple-touch-icon.png", "/app.js"] {
            let kind = if path.ends_with(".png") { "image/png" }
                else { "text/javascript; charset=utf-8" };
            manifest(dir.path(), json!([entry(path, &path[1..], kind)]));
            assert!(Pages::load(dir.path()).is_err(), "{path}");
        }
    }
    #[test]
    fn links_permissions_and_size() {
        let dir = fixture();
        let link = dir.path().join("link");
        symlink(dir.path(), &link).unwrap();
        assert!(matches!(Pages::load(&link), Err(PagesError::Unsafe(_))));
        fs::remove_file(&link).unwrap();
        fs::remove_file(dir.path().join("app.js")).unwrap();
        symlink("index.html", dir.path().join("app.js")).unwrap();
        assert!(matches!(Pages::load(dir.path()), Err(PagesError::Unsafe(_))));
        fs::remove_file(dir.path().join("app.js")).unwrap();
        fs::write(dir.path().join("app.js"), b"x").unwrap();
        fs::set_permissions(dir.path().join("app.js"), fs::Permissions::from_mode(0o664)).unwrap();
        assert!(matches!(Pages::load(dir.path()), Err(PagesError::Unsafe(_))));
        fs::set_permissions(dir.path().join("app.js"), fs::Permissions::from_mode(0o644)).unwrap();
        fs::File::options().write(true).open(dir.path().join("app.js")).unwrap()
            .set_len(8 * 1024 * 1024 + 1).unwrap();
        assert!(Pages::load(dir.path()).is_err());
        symlink(dir.path(), &link).unwrap();
        manifest(dir.path(), json!([entry("/link/app.js", "link/app.js",
            "text/javascript; charset=utf-8")]));
        assert!(matches!(Pages::load(dir.path()), Err(PagesError::Unsafe(_))));
    }
    #[test]
    fn build_script_output_loads() {
        use std::process::Command;
        if Command::new("node").arg("--version").output().is_err() {
            eprintln!("node unavailable; skipping build integration");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let output = Command::new("node").arg(root.join("apps/nova-pwa/build.mjs"))
            .arg(dir.path()).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let pages = Pages::load(dir.path()).ok().expect("built pages load");
        for path in ["/", "/app.js", "/shim.js"] { assert!(pages.get(path).is_some()); }
    }
}
