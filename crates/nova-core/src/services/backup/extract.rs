use std::{fs::{self, File, OpenOptions}, io::{BufRead, BufReader, Read, Seek, SeekFrom, Write}, os::unix::{ffi::OsStrExt, fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt}}, path::{Path, PathBuf}, time::{Duration, SystemTime}};
use sha2::{Digest, Sha256};
use super::seal;

#[derive(Debug)]
pub(crate) struct Restored { pub created_at: i64, pub core_version: String, pub schema: i64, pub files: usize, pub excluded: Vec<String>, pub warnings: Vec<String> }
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExtractError { WrongPassphrase, Corrupt, Unsupported, NewerSchema, Exists, NoSpace, Permission, Io }
impl From<std::io::Error> for ExtractError {
    fn from(e: std::io::Error) -> Self {
        match e.raw_os_error() { Some(libc::ENOSPC) | Some(libc::EDQUOT) => Self::NoSpace, Some(libc::EACCES) | Some(libc::EPERM) => Self::Permission, Some(libc::EEXIST) => Self::Exists, _ => Self::Io }
    }
}
impl std::fmt::Display for ExtractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self { Self::WrongPassphrase => "Contraseña incorrecta.", Self::Corrupt => "La copia está dañada.", Self::Unsupported => "Formato no compatible.", Self::NewerSchema => "La copia requiere una versión más reciente.", Self::Exists => "El destino ya existe.", Self::NoSpace => "No hay espacio.", Self::Permission => "No hay permiso.", Self::Io => "No se pudo restaurar la copia." })
    }
}
#[derive(serde::Deserialize)]
struct Manifest { format: u64, core_version: String, schema: i64, created_at: i64, files: Vec<ManifestFile>, excluded: Vec<String>, warnings: Vec<String> }
#[derive(serde::Deserialize)]
struct ManifestFile { path: String, bytes: u64, sha256: String }
fn valid_path(path: &str) -> bool {
    !path.is_empty() && path.len() <= 4096 && !path.starts_with('/')
        && !path.chars().any(|c| c == '\\' || c.is_control())
        && path.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
}
fn valid_paths(paths: &[&str]) -> bool {
    if paths.len() > 200_000 || paths.iter().any(|p| !valid_path(p)) { return false; }
    let mut seen = std::collections::HashSet::with_capacity(paths.len());
    if paths.iter().any(|p| !seen.insert(*p)) { return false; }
    paths.iter().all(|p| p.match_indices('/').all(|(i, _)| !seen.contains(&p[..i])))
}
pub(crate) fn clean_stale(parent: &Path, prefix: &std::ffi::OsStr) {
    let Ok(entries) = fs::read_dir(parent) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name(); let bytes = name.as_bytes(); let prefix = prefix.as_bytes();
        let Some(suffix) = bytes.strip_prefix(prefix) else { continue };
        if suffix.len() != 32 || !suffix.iter().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b)) { continue; }
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else { continue };
        if !metadata.file_type().is_dir() { continue; }
        if metadata.modified().ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|age| age > Duration::from_secs(3600)) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}
struct WorkDir(PathBuf);
impl Drop for WorkDir { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
fn directory(path: &Path) -> Result<(), ExtractError> {
    fs::DirBuilder::new().mode(0o700).create(path).map_err(ExtractError::from)
}
fn sync_dir(path: &Path) -> Result<(), ExtractError> { File::open(path).and_then(|f| f.sync_all()).map_err(ExtractError::from) }
fn check_db(path: &Path, schema: Option<i64>) -> Result<(), ExtractError> {
    let db = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW).map_err(|_| ExtractError::Corrupt)?;
    let integrity: String = db.query_row("PRAGMA integrity_check", [], |r| r.get(0)).map_err(|_| ExtractError::Corrupt)?;
    if integrity != "ok" { return Err(ExtractError::Corrupt); }
    if let Some(schema) = schema {
        let actual: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(|_| ExtractError::Corrupt)?;
        if actual != schema { return Err(ExtractError::Corrupt); }
    }
    Ok(())
}
pub(crate) fn extract(passphrase: &str, archive: &Path, target: &Path, max_schema: i64) -> Result<Restored, ExtractError> {
    let archive=File::open(archive).map_err(|_|ExtractError::Io)?;
    extract_file(passphrase,archive,target,max_schema)
}
pub(crate) fn extract_file(passphrase: &str, archive: File, target: &Path, max_schema: i64) -> Result<Restored, ExtractError> {
    let parent = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = target.file_name().ok_or(ExtractError::Io)?;
    let mut prefix = name.to_os_string(); prefix.push(".partial-");
    clean_stale(parent, &prefix);
    match fs::symlink_metadata(target) { Ok(_) => return Err(ExtractError::Exists), Err(e) if e.kind()==std::io::ErrorKind::NotFound => (), Err(e) => return Err(e.into()) }
    let work = loop {
        let mut random = [0u8;16]; getrandom::fill(&mut random).map_err(|_| ExtractError::Io)?;
        let mut name = name.to_os_string(); name.push(format!(".partial-{}", random.iter().map(|b| format!("{b:02x}")).collect::<String>()));
        let path = parent.join(name);
        match fs::DirBuilder::new().mode(0o700).create(&path) { Ok(()) => break WorkDir(path), Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists => continue, Err(e) => return Err(e.into()) }
    };
    let payload_path=work.0.join("payload.tar.gz");
    let mut payload=OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&payload_path).map_err(ExtractError::from)?;
    payload.set_permissions(fs::Permissions::from_mode(0o600)).map_err(ExtractError::from)?;
    struct Output<'a> { file: &'a mut File, error: Option<ExtractError> }
    impl Write for Output<'_> {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> { self.file.write(data).inspect_err(|e| self.error = Some(ExtractError::from(std::io::Error::from_raw_os_error(e.raw_os_error().unwrap_or(0))))) }
        fn flush(&mut self) -> std::io::Result<()> { self.file.flush().inspect_err(|e| self.error = Some(ExtractError::from(std::io::Error::from_raw_os_error(e.raw_os_error().unwrap_or(0))))) }
    }
    let mut output = Output { file: &mut payload, error: None };
    seal::open(passphrase,archive, &mut output).map_err(|e|match e { seal::SealError::WrongPassphrase=>ExtractError::WrongPassphrase, seal::SealError::Corrupt=>ExtractError::Corrupt, seal::SealError::Unsupported=>ExtractError::Unsupported, seal::SealError::Io=>output.error.unwrap_or(ExtractError::Io) })?;
    payload.seek(SeekFrom::Start(0)).map_err(ExtractError::from)?;
    let mut tar=tar::Archive::new(flate2::bufread::GzDecoder::new(BufReader::new(payload)));
    let mut entries=tar.entries().map_err(|_|ExtractError::Corrupt)?;
    let mut first=entries.next().ok_or(ExtractError::Corrupt)?.map_err(|_|ExtractError::Corrupt)?;
    if first.path_bytes().as_ref()!=b"manifest.json" || !first.header().entry_type().is_file() { return Err(ExtractError::Corrupt); }
    if first.size()>64*1024*1024 { return Err(ExtractError::Unsupported); }
    let mut last_size=first.size();
    let manifest: Manifest=serde_json::from_reader(&mut first).map_err(|_|ExtractError::Corrupt)?; drop(first);
    if manifest.format!=1 { return Err(ExtractError::Unsupported); }
    if manifest.schema>max_schema { return Err(ExtractError::NewerSchema); }
    if !valid_paths(&manifest.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>()) { return Err(ExtractError::Corrupt); }
    let state=work.0.join("state"); directory(&state)?;
    let mut dirs=vec![state.clone()];
    for expected in &manifest.files {
        let mut entry=entries.next().ok_or(ExtractError::Corrupt)?.map_err(|_|ExtractError::Corrupt)?;
        if !entry.header().entry_type().is_file() || entry.path_bytes().as_ref()!=expected.path.as_bytes() || entry.size()!=expected.bytes { return Err(ExtractError::Corrupt); }
        last_size=entry.size();
        let path=state.join(&expected.path); let mut current=state.clone();
        if let Some(parent)=Path::new(&expected.path).parent() { for component in parent.components() { current.push(component); if !current.exists() { directory(&current)?; dirs.push(current.clone()); } } }
        let mut out=OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).map_err(ExtractError::from)?;
        out.set_permissions(fs::Permissions::from_mode(0o600)).map_err(ExtractError::from)?;
        let mut hash=Sha256::new(); let mut total=0u64; let mut buf=[0u8;65536];
        let mut limited = (&mut entry).take(expected.bytes);
        loop { let n=limited.read(&mut buf).map_err(|_|ExtractError::Corrupt)?; if n==0 {break} total=total.checked_add(n as u64).ok_or(ExtractError::Corrupt)?; hash.update(&buf[..n]); out.write_all(&buf[..n]).map_err(ExtractError::from)?; }
        if total!=expected.bytes || format!("{:x}",hash.finalize())!=expected.sha256 { return Err(ExtractError::Corrupt); }
        out.sync_all().map_err(ExtractError::from)?;
    }
    drop(entries);
    let mut gzip=tar.into_inner();
    // The iterator leaves the final entry's block padding unread.
    let padding=((512-last_size%512)%512) as usize;
    let mut pad=[0u8;511]; gzip.read_exact(&mut pad[..padding]).map_err(|_|ExtractError::Corrupt)?;
    let mut tail=Vec::new(); (&mut gzip).take(64*1024+1).read_to_end(&mut tail).map_err(|_|ExtractError::Corrupt)?;
    if !(1024..=64*1024).contains(&tail.len()) || tail.iter().any(|b| *b!=0) { return Err(ExtractError::Corrupt); }
    let mut compressed=gzip.into_inner();
    if !compressed.fill_buf().map_err(|_|ExtractError::Io)?.is_empty() { return Err(ExtractError::Corrupt); }
    check_db(&state.join("core.db"),Some(manifest.schema))?;
    let engram=state.join("brain/root/.engram-brain/engram.db"); if engram.exists() { check_db(&engram,None)?; }
    for dir in dirs.iter().rev() { sync_dir(dir)?; }
    fs::remove_file(payload_path).map_err(ExtractError::from)?; sync_dir(&work.0)?;
    match fs::symlink_metadata(target) { Ok(_) => return Err(ExtractError::Exists), Err(e) if e.kind()==std::io::ErrorKind::NotFound => (), Err(e) => return Err(e.into()) }
    rustix::fs::renameat_with(rustix::fs::CWD, &state, rustix::fs::CWD, target, rustix::fs::RenameFlags::NOREPLACE).map_err(|e| ExtractError::from(std::io::Error::from_raw_os_error(e.raw_os_error())))?;
    // Publication has succeeded even if the final parent sync fails.
    let _ = sync_dir(parent);
    Ok(Restored { created_at:manifest.created_at, core_version:manifest.core_version, schema:manifest.schema, files:manifest.files.len(), excluded:manifest.excluded, warnings:manifest.warnings })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::backup::archive::{self, tests::{fixture, enough, PASS, NOW}};
    #[test]
    fn path_validation() {
        assert!(valid_paths(&["core.db", "a/b"]));
        for path in ["/absolute", "../evil", "a/../evil", ".", "a/./b", "", "a//b", "a\\b", "a\nb"] {
            assert!(!valid_paths(&[path]), "accepted {path:?}");
        }
        assert!(!valid_paths(&["a", "a"]));
        assert!(!valid_paths(&["a", "a/b"]));
        assert!(!valid_paths(&[&"x".repeat(4097)]));
    }
    fn sealed(entries: &[(tar::EntryType, &str, &[u8])]) -> Vec<u8> {
        let mut gz=flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        for (kind,name,data) in entries {
            let mut h=tar::Header::new_gnu(); h.set_entry_type(*kind); h.set_size(data.len() as u64); h.set_mode(0o600);
            h.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes()); h.set_cksum();
            gz.write_all(h.as_bytes()).unwrap(); gz.write_all(data).unwrap();
            gz.write_all(&vec![0; (512-data.len()%512)%512]).unwrap();
        }
        gz.write_all(&[0;1024]).unwrap(); let gz=gz.finish().unwrap();
        let keys=seal::BackupKeys::create_test(PASS).unwrap(); let mut output=Vec::new(); seal::seal(&keys, &gz[..], &mut output).unwrap(); output
    }
    #[test]
    fn rejected_archives() {
        use tar::EntryType as T;
        let file = |path: &str, bytes: u64, hash: &str| serde_json::json!({"path":path,"bytes":bytes,"sha256":hash});
        let hash=format!("{:x}",Sha256::digest(b"x"));
        let manifest = |files: Vec<serde_json::Value>, schema: i64, format: u64| serde_json::to_vec(&serde_json::json!({"format":format,"schema":schema,"core_version":"x","created_at":0,"files":files,"excluded":[],"warnings":[]})).unwrap();
        let good=manifest(vec![file("a",1,&hash)],0,1);
        let cases: Vec<(&str,Vec<u8>,ExtractError)> = vec![
            ("symlink",sealed(&[(T::Regular,"manifest.json",&good),(T::Symlink,"a",b"x")]),ExtractError::Corrupt),
            ("parent",sealed(&[(T::Regular,"manifest.json",&manifest(vec![file("../evil",1,&hash)],0,1))]),ExtractError::Corrupt),
            ("absolute",sealed(&[(T::Regular,"manifest.json",&manifest(vec![file("/evil",1,&hash)],0,1))]),ExtractError::Corrupt),
            ("unlisted",sealed(&[(T::Regular,"manifest.json",&good),(T::Regular,"b",b"x")]),ExtractError::Corrupt),
            ("missing",sealed(&[(T::Regular,"manifest.json",&good)]),ExtractError::Corrupt),
            ("hash",sealed(&[(T::Regular,"manifest.json",&manifest(vec![file("a",1,"wrong")],0,1)),(T::Regular,"a",b"x")]),ExtractError::Corrupt),
            ("size",sealed(&[(T::Regular,"manifest.json",&manifest(vec![file("a",2,&hash)],0,1)),(T::Regular,"a",b"x")]),ExtractError::Corrupt),
            ("duplicate",sealed(&[(T::Regular,"manifest.json",&manifest(vec![file("a",1,&hash),file("a",1,&hash)],0,1))]),ExtractError::Corrupt),
            ("order",sealed(&[(T::Regular,"manifest.json",&manifest(vec![file("a",1,&hash),file("b",1,&hash)],0,1)),(T::Regular,"b",b"x"),(T::Regular,"a",b"x")]),ExtractError::Corrupt),
            ("trailing",sealed(&[(T::Regular,"manifest.json",&good),(T::Regular,"a",b"x"),(T::Regular,"b",b"x")]),ExtractError::Corrupt),
            ("first",sealed(&[(T::Regular,"a",b"x"),(T::Regular,"manifest.json",&good)]),ExtractError::Corrupt),
            ("schema",sealed(&[(T::Regular,"manifest.json",&manifest(vec![],43,1))]),ExtractError::NewerSchema),
            ("format",sealed(&[(T::Regular,"manifest.json",&manifest(vec![],0,2))]),ExtractError::Unsupported),
        ];
        let t=tempfile::tempdir().unwrap(); let archive=t.path().join("archive"); let parent=t.path().join("out"); fs::create_dir(&parent).unwrap();
        for (name,data,error) in cases { fs::write(&archive,data).unwrap(); assert_eq!(extract(PASS,&archive,&parent.join("target"),42).unwrap_err(),error,"{name}"); assert_eq!(fs::read_dir(&parent).unwrap().count(),0,"{name}"); }
        let data=sealed(&[(T::Regular,"manifest.json",&good)]);
        for (name,pass,bytes,error) in [("password","wrong",data.clone(),ExtractError::WrongPassphrase),("flipped",PASS,{let mut b=data.clone(); *b.last_mut().unwrap()^=1; b},ExtractError::Corrupt),("truncated",PASS,data[..data.len()-1].to_vec(),ExtractError::Corrupt)] { fs::write(&archive,bytes).unwrap(); assert_eq!(extract(pass,&archive,&parent.join("target"),42).unwrap_err(),error,"{name}"); assert_eq!(fs::read_dir(&parent).unwrap().count(),0); }
        fs::create_dir(parent.join("target")).unwrap(); fs::write(parent.join("target/keep"),b"safe").unwrap(); fs::write(&archive,data).unwrap(); assert_eq!(extract(PASS,&archive,&parent.join("target"),42).unwrap_err(),ExtractError::Exists); assert_eq!(fs::read(parent.join("target/keep")).unwrap(),b"safe"); assert_eq!(fs::read_dir(&parent).unwrap().count(),1);
        let empty=parent.join("empty"); fs::create_dir(&empty).unwrap(); assert_eq!(extract(PASS,&archive,&empty,42).unwrap_err(),ExtractError::Exists); assert_eq!(fs::read_dir(&empty).unwrap().count(),0);
        let link=parent.join("link"); std::os::unix::fs::symlink(&empty,&link).unwrap(); assert_eq!(extract(PASS,&archive,&link,42).unwrap_err(),ExtractError::Exists); assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink()); assert_eq!(fs::read_link(&link).unwrap(),empty); assert_eq!(fs::read_dir(&parent).unwrap().count(),3);
    }
    #[test]
    fn round_trip() {
        let (t,state,dest,keys)=fixture();
        let brain=state.join("brain/root/.engram-brain"); fs::create_dir_all(&brain).unwrap();
        rusqlite::Connection::open(brain.join("engram.db")).unwrap().execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (9)").unwrap();
        rusqlite::Connection::open(state.join("core.db")).unwrap().execute_batch("INSERT INTO t VALUES (7)").unwrap();
        let sessions=state.join("brain/root/sessions"); fs::create_dir_all(&sessions).unwrap(); fs::write(sessions.join("note"),b"hello").unwrap(); fs::write(sessions.join("z".repeat(180)),b"long").unwrap();
        let (info,_)=archive::create(&state,&keys,&dest,archive::Kind::Manual,NOW,&enough).unwrap();
        let target=t.path().join("restored");
        let archive_path=dest.join(info.file); let mut plain=Vec::new(); seal::open(PASS,File::open(&archive_path).unwrap(),&mut plain).unwrap();
        let mut original_tar=Vec::new(); flate2::read::GzDecoder::new(&plain[..]).read_to_end(&mut original_tar).unwrap();
        let reject_parent=t.path().join("reject"); fs::create_dir(&reject_parent).unwrap();
        for case in ["bomb", "hidden", "gzip_trailing"] {
            let mut gzip=flate2::write::GzEncoder::new(Vec::new(),flate2::Compression::fast()); gzip.write_all(&original_tar).unwrap();
            if case=="bomb" { for _ in 0..3200 { gzip.write_all(&[0;65536]).unwrap(); } }
            if case=="hidden" { let mut h=tar::Header::new_gnu(); h.set_path("hidden").unwrap(); h.set_size(0); h.set_mode(0o600); h.set_cksum(); gzip.write_all(h.as_bytes()).unwrap(); }
            let mut compressed=gzip.finish().unwrap(); if case=="gzip_trailing" { compressed.extend_from_slice(b"extra"); }
            let mut bad=Vec::new(); seal::seal(&keys,&compressed[..],&mut bad).unwrap(); let path=t.path().join("bad"); fs::write(&path,bad).unwrap();
            assert_eq!(extract(PASS,&path,&reject_parent.join("target"),42).unwrap_err(),ExtractError::Corrupt,"{case}"); assert_eq!(fs::read_dir(&reject_parent).unwrap().count(),0,"{case}");
        }
        let mut tar=tar::Archive::new(flate2::read::GzDecoder::new(&plain[..])); let mut entries=tar.entries().unwrap();
        let manifest: Manifest=serde_json::from_reader(entries.next().unwrap().unwrap()).unwrap();
        let restored=extract(PASS,&archive_path,&target,42).unwrap();
        assert_eq!(restored.schema,42);
        let rows = |p: &Path| { let db=rusqlite::Connection::open(p).unwrap(); let mut q=db.prepare("SELECT x FROM t ORDER BY x").unwrap(); let rows=q.query_map([], |r| r.get::<_, i64>(0)).unwrap().collect::<Result<Vec<_>,_>>().unwrap(); rows };
        for file in &manifest.files {
            let extracted=fs::read(target.join(&file.path)).unwrap(); assert_eq!(format!("{:x}",Sha256::digest(&extracted)),file.sha256);
            if file.path.ends_with("core.db") || file.path.ends_with("engram.db") { assert_eq!(rows(&state.join(&file.path)),rows(&target.join(&file.path))); }
            else { assert_eq!(fs::read(state.join(&file.path)).unwrap(),extracted); }
        }
    }
}
