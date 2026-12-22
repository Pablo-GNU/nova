//! Isolated Office document preview conversion.
use std::{path::{Path, PathBuf}, process::{Command, Stdio}, time::{Duration, Instant}};
#[cfg(unix)]
use std::os::unix::{fs::DirBuilderExt, process::CommandExt};

const UNAVAILABLE: &str = "La vista previa no está disponible en el servidor";
const FAILED: &str = "No se pudo convertir el documento";
const TIMED_OUT: &str = "La vista previa tardó demasiado";
const MAX_PDF: u64 = 50 * 1024 * 1024;

/// Conversion override scoped to a work directory, for integration tests.
#[doc(hidden)]
pub type PreviewConverter = fn(&Path, &Path, Duration) -> Result<PathBuf, String>;
#[doc(hidden)]
pub fn set_converter_for_test(work: PathBuf, converter: Option<PreviewConverter>) {
    let mut overrides = converter_overrides().lock().unwrap();
    if let Some(converter) = converter { overrides.insert(work, converter); } else { overrides.remove(&work); }
}
fn converter_overrides() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, PreviewConverter>> {
    static OVERRIDES: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, PreviewConverter>>> = std::sync::OnceLock::new();
    OVERRIDES.get_or_init(Default::default)
}
pub(crate) fn delivery_converter(work: &Path) -> PreviewConverter {
    converter_overrides().lock().unwrap().get(work).copied().unwrap_or(convert_to_pdf)
}

pub fn needs_preview(name: &str, mime: &str) -> bool {
    let extension = Path::new(name).extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    let mime = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    ["doc", "docx", "odt", "rtf", "xls", "xlsx", "ods", "ppt", "pptx", "odp"].contains(&extension.as_str()) || [
        "application/msword", "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "application/vnd.oasis.opendocument.text", "application/rtf", "text/rtf",
        "application/vnd.ms-excel", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "application/vnd.oasis.opendocument.spreadsheet", "application/vnd.ms-powerpoint",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation", "application/vnd.oasis.opendocument.presentation",
    ].contains(&mime.as_str())
}

fn find_soffice_in(paths: &[&Path]) -> Result<PathBuf, String> {
    paths.iter().find(|p| p.is_file()).map(|p| p.to_path_buf()).ok_or_else(|| UNAVAILABLE.into())
}

fn bwrap_args(temp: &Path, soffice: &Path, name: &str) -> Vec<String> {
    let mut args: Vec<String> = ["--unshare-all", "--die-with-parent", "--new-session", "--ro-bind", "/usr", "/usr"].map(str::to_string).into();
    for (path, target) in [("/bin", "usr/bin"), ("/lib", "usr/lib"), ("/lib64", "usr/lib64"), ("/sbin", "usr/sbin")] {
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            args.extend(if meta.file_type().is_symlink() { ["--symlink", target, path] } else { ["--ro-bind", path, path] }.map(str::to_string));
        }
    }
    for path in ["/etc/fonts", "/etc/ld.so.cache", "/etc/libreoffice", "/etc/ssl", "/etc/ca-certificates", "/etc/resolv.conf", "/etc/hosts", "/etc/nsswitch.conf", "/etc/passwd", "/etc/group", "/etc/localtime"] {
        args.extend(["--ro-bind-try", path, path].map(str::to_string));
    }
    args.extend(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "--bind"].map(str::to_string));
    args.push(temp.to_string_lossy().into_owned());
    args.extend(["/work", "--setenv", "HOME", "/work", "--chdir", "/work", "--"].map(str::to_string));
    args.push(soffice.to_string_lossy().into_owned());
    args.extend(["--headless", "--norestore", "--convert-to", "pdf", "--outdir", "/work"].map(str::to_string));
    args.push(format!("/work/{name}"));
    args
}

struct PrivateDir(PathBuf);
impl Drop for PrivateDir { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }

/// The returned PDF is inside a fresh private directory; the caller owns its cleanup.
pub fn convert_to_pdf(input: &Path, work_dir: &Path, timeout: Duration) -> Result<PathBuf, String> {
    let soffice = find_soffice_in(&[Path::new("/usr/bin/soffice"), Path::new("/usr/lib/libreoffice/program/soffice")])?;
    let name = input.file_name().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).ok_or(FAILED)?;
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|_| FAILED)?;
    let suffix: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let dir = work_dir.join(format!("office-preview-{suffix}"));
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)] builder.mode(0o700);
    builder.create(&dir).map_err(|_| FAILED)?;
    let guard = PrivateDir(dir.clone());
    std::fs::copy(input, dir.join(name)).map_err(|_| FAILED)?;
    let mut command = Command::new("/usr/bin/bwrap");
    command.args(bwrap_args(&dir, &soffice, name)).env_clear().env("PATH", "/usr/bin:/bin").env("HOME", "/work").env("LANG", "C.UTF-8").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)] command.process_group(0);
    let mut child = command.spawn().map_err(|_| FAILED)?;
    #[cfg(unix)]
    let group = rustix::process::Pid::from_raw(child.id() as i32);
    let start = Instant::now();
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => break if status.success() { Ok(()) } else { Err(FAILED) },
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(10).min(timeout.saturating_sub(start.elapsed()))),
            Ok(None) => break Err(TIMED_OUT),
            Err(_) => break Err(FAILED),
        }
    };
    #[cfg(unix)] if let Some(group) = group { let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL); }
    if result.is_err() { let _ = child.kill(); let _ = child.wait(); }
    result?;
    let pdf = dir.join(Path::new(name).with_extension("pdf"));
    let metadata = std::fs::symlink_metadata(&pdf).map_err(|_| FAILED)?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_PDF { return Err(FAILED.into()); }
    std::mem::forget(guard);
    Ok(pdf)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn office_preview_types() {
        for ext in ["doc", "docx", "odt", "rtf", "xls", "xlsx", "ods", "ppt", "pptx", "odp"] {
            assert!(needs_preview(&format!("file.{ext}"), "application/octet-stream"), "{ext}");
        }
        assert!(needs_preview("file", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"));
        for ext in ["csv", "txt", "pdf", "png"] { assert!(!needs_preview(&format!("file.{ext}"), "application/octet-stream")); }
    }
    #[test]
    fn office_preview_isolation() {
        let args = bwrap_args(Path::new("/tmp/private"), Path::new("/usr/bin/soffice"), "file.docx");
        assert!(!args.iter().any(|a| a == "--share-net"));
        assert!(args.contains(&"--unshare-all".into()));
        for path in ["/etc/fonts", "/etc/ld.so.cache", "/etc/libreoffice"] {
            assert!(args.windows(3).any(|x| x == ["--ro-bind-try", path, path]), "missing {path}");
        }
        let binds: Vec<_> = args.windows(3).filter(|a| a[0] == "--bind").collect();
        assert_eq!(binds.len(), 1);
        assert_eq!(binds[0], ["--bind", "/tmp/private", "/work"]);
    }
    // A minimal stored ZIP keeps the conversion test independent of external archive tools.
    fn docx() -> Vec<u8> {
        let files = [
            ("[Content_Types].xml", r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#),
            ("_rels/.rels", r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#),
            ("word/document.xml", r#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p></w:body></w:document>"#),
        ];
        fn u16le(v: &mut Vec<u8>, n: u16) { v.extend(n.to_le_bytes()); }
        fn u32le(v: &mut Vec<u8>, n: u32) { v.extend(n.to_le_bytes()); }
        let mut out = Vec::new(); let mut central = Vec::new();
        for (name, body) in files {
            let mut crc = !0u32;
            for b in body.bytes() { crc ^= b as u32; for _ in 0..8 { crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1)); } }
            crc = !crc;
            let size = body.len() as u32; let offset = out.len() as u32;
            u32le(&mut out, 0x04034b50); u16le(&mut out, 20); for _ in 0..4 { u16le(&mut out, 0); }
            u32le(&mut out, crc); u32le(&mut out, size); u32le(&mut out, size); u16le(&mut out, name.len() as u16); u16le(&mut out, 0); out.extend(name.as_bytes()); out.extend(body.as_bytes());
            u32le(&mut central, 0x02014b50); u16le(&mut central, 20); u16le(&mut central, 20); for _ in 0..4 { u16le(&mut central, 0); }
            u32le(&mut central, crc); u32le(&mut central, size); u32le(&mut central, size); u16le(&mut central, name.len() as u16); for _ in 0..4 { u16le(&mut central, 0); } u32le(&mut central, 0); u32le(&mut central, offset); central.extend(name.as_bytes());
        }
        let offset = out.len() as u32; let size = central.len() as u32; out.extend(central);
        u32le(&mut out, 0x06054b50); u16le(&mut out, 0); u16le(&mut out, 0); u16le(&mut out, 3); u16le(&mut out, 3); u32le(&mut out, size); u32le(&mut out, offset); u16le(&mut out, 0); out
    }
    #[test]
    fn office_preview_conversion() {
        if !Path::new("/usr/bin/bwrap").is_file() || find_soffice_in(&[Path::new("/usr/bin/soffice"), Path::new("/usr/lib/libreoffice/program/soffice")]).is_err() {
            eprintln!("skipping Office conversion: soffice or bwrap unavailable"); return;
        }
        let work = tempfile::tempdir().unwrap();
        let input = work.path().join("example.docx");
        std::fs::write(&input, docx()).unwrap();
        let pdf = convert_to_pdf(&input, work.path(), Duration::from_secs(60)).unwrap();
        assert!(std::fs::read(pdf).unwrap().starts_with(b"%PDF-"));
    }
    #[test]
    fn office_preview_missing_soffice() {
        assert_eq!(find_soffice_in(&[]).unwrap_err(), "La vista previa no está disponible en el servidor");
    }
}
