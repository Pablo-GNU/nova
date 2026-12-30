use std::{fs::{self, File, OpenOptions}, io, os::unix::fs::{DirBuilderExt, OpenOptionsExt}, path::{Path, PathBuf}};
use super::{collect::{self, Warning}, pack, seal::BackupKeys};
#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub(crate) enum Kind { Automatic, Manual }
#[derive(Debug)] pub(crate) struct BackupInfo { pub file: String, pub bytes: u64, pub created_at: i64, pub kind: Kind }
#[derive(Debug, PartialEq, Eq)] pub(crate) enum BackupError { NoSpace, Database, Files, Keys, Verify, Io }
impl std::fmt::Display for BackupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self { Self::NoSpace => "No hay espacio suficiente.", Self::Database => "No se pudo copiar la base de datos.", Self::Files => "No se pudieron copiar los archivos.", Self::Keys => "No se pudieron usar las claves.", Self::Verify => "No se pudo verificar la copia.", Self::Io => "No se pudo guardar la copia." })
    }
}
fn log<E: std::fmt::Display>(stage: &str, error: E) -> E { eprintln!("backup: {stage}: {error}"); error }
struct WorkDir(PathBuf);
impl Drop for WorkDir { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
fn partial(name: &str) -> bool { name.strip_prefix(".partial-").is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())) }
fn estimate(state: &Path) -> Result<u64, BackupError> { estimate_with_limit(state, 200_000) }
fn estimate_with_limit(state: &Path, limit: usize) -> Result<u64, BackupError> {
    let mut total = 0u64; let mut overflow = false;
    let databases = ["core.db", "core.db-wal", "brain/root/.engram-brain/engram.db", "brain/root/.engram-brain/engram.db-wal"];
    for (name, degradable) in collect::PATHS.iter().map(|p| (*p,false)).chain(databases.iter().map(|p| (*p, p.contains("engram.db")))).chain(collect::AGENT_PATHS.iter().map(|p| (*p,true))) {
        let walk = (|| -> io::Result<()> {
            let mut path = state.to_path_buf();
            let components: Vec<_> = Path::new(name).components().collect();
            for (i,c) in components.iter().enumerate() {
                path.push(c.as_os_str());
                let m = match fs::symlink_metadata(&path) { Ok(m) => m, Err(e) if e.kind()==io::ErrorKind::NotFound => return Ok(()), Err(e) => return Err(e) };
                if m.file_type().is_symlink() || (i+1 < components.len() && !m.is_dir()) { return Ok(()); }
            }
            let mut stack=vec![path]; let mut count=0usize;
            while let Some(path)=stack.pop() {
                let m=match fs::symlink_metadata(&path) { Ok(m)=>m, Err(e) if e.kind()==io::ErrorKind::NotFound=>continue, Err(e)=>return Err(e) };
                count+=1; if count>limit { return Err(io::Error::other("entry limit exceeded")); }
                if m.is_file() { total=match total.checked_add(m.len()) { Some(v)=>v, None=>{ overflow=true; return Err(io::Error::other("size overflow")); } }; }
                else if m.is_dir() {
                    let entries=match fs::read_dir(&path) { Ok(v)=>v, Err(e) if e.kind()==io::ErrorKind::NotFound=>continue, Err(e)=>return Err(e) };
                    for entry in entries { match entry { Ok(e)=>{ stack.push(e.path()); if stack.len()+count>limit { return Err(io::Error::other("entry limit exceeded")); } }, Err(e) if e.kind()==io::ErrorKind::NotFound=>(), Err(e)=>return Err(e) } }
                }
            }
            Ok(())
        })();
        if let Err(e)=walk { eprintln!("backup: estimate {name}: {e}"); if overflow { return Err(BackupError::NoSpace); } if !degradable { return Err(BackupError::Files); } }
    }
    Ok(total)
}
pub(crate) fn disk_space(path: &Path) -> io::Result<(u64,u64)> {
    let v=rustix::fs::statvfs(path).map_err(io::Error::from)?;
    Ok((v.f_bavail.saturating_mul(v.f_frsize),v.f_blocks.saturating_mul(v.f_frsize)))
}
pub(crate) fn create(state: &Path, keys: &BackupKeys, dest: &Path, kind: Kind, now: i64, space: &dyn Fn(&Path) -> io::Result<(u64,u64)>) -> Result<(BackupInfo,Vec<Warning>),BackupError> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dest).map_err(|e| { log("create destination", e); BackupError::Io })?;
    for entry in fs::read_dir(dest).map_err(|e| { log("read destination", e); BackupError::Io })? {
        let entry=entry.map_err(|e| { log("read destination entry", e); BackupError::Io })?;
        if entry.file_name().to_str().is_some_and(partial) && entry.file_type().map_err(|e| { log("partial type", e); BackupError::Io })?.is_dir() { fs::remove_dir_all(entry.path()).map_err(|e| { log("remove partial", e); BackupError::Io })?; }
    }
    let estimate=estimate(state)?; let (free,total)=space(dest).map_err(|e| { log("disk space", e); BackupError::Io })?;
    if u128::from(free) < u128::from(estimate)*3+512*1024*1024 || u128::from(free)*50 < u128::from(total) { return Err(BackupError::NoSpace); }
    let dt=chrono::DateTime::from_timestamp(now,0).ok_or(BackupError::Io)?;
    let date=dt.format("%Y%m%d-%H%M%S").to_string();
    if date.len()!=15 || !date.bytes().enumerate().all(|(i,b)| if i==8 { b==b'-' } else { b.is_ascii_digit() }) { return Err(BackupError::Io); }
    let work=loop {
        let mut random=[0u8;16]; getrandom::fill(&mut random).map_err(|e| { log("random", e); BackupError::Io })?;
        let name=format!(".partial-{}",random.iter().map(|b|format!("{b:02x}")).collect::<String>()); let path=dest.join(name);
        match fs::DirBuilder::new().mode(0o700).create(&path) { Ok(()) => break WorkDir(path), Err(e) if e.kind()==io::ErrorKind::AlreadyExists => continue, Err(e) => { log("create partial", e); return Err(BackupError::Io) } }
    };
    let staging=work.0.join("staging"); let scratch=work.0.join("scratch");
    for path in [&staging,&scratch] { fs::DirBuilder::new().mode(0o700).create(path).map_err(|e| { log("create staging", e); BackupError::Io })?; }
    let collected=collect::collect(state,&staging,&scratch).map_err(|e|match e { collect::CollectError::Database => BackupError::Database, collect::CollectError::Tree => BackupError::Files, collect::CollectError::Io => BackupError::Io })?;
    let db=rusqlite::Connection::open_with_flags(staging.join("core.db"),rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| { log("open core.db", e); BackupError::Database })?;
    let schema=db.query_row("PRAGMA user_version",[],|row|row.get(0)).map_err(|e| { log("schema core.db", e); BackupError::Database })?; drop(db);
    let path=work.0.join("archive"); let mut out=OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&path).map_err(|e| { log("create archive", e); BackupError::Io })?;
    let meta=pack::Meta { created_at:now,schema,excluded:&collected.excluded,skipped:collected.skipped,warnings:&collected.warnings };
    pack::pack(&staging,&collected.files,&meta,keys,&mut out).map_err(|e|match log("pack", e) { pack::PackError::Io=>BackupError::Io,pack::PackError::Keys=>BackupError::Keys,pack::PackError::Verify=>BackupError::Verify })?;
    out.sync_all().map_err(|e| { log("sync archive", e); BackupError::Io })?; let bytes=out.metadata().map_err(|e| { log("archive metadata", e); BackupError::Io })?.len(); drop(out);
    let label=match kind { Kind::Automatic=>"auto", Kind::Manual=>"manual" };
    for n in 1..=9 {
        let suffix=if n==1 { String::new() } else { format!("-{n}") }; let file=format!("nova-{date}-{label}{suffix}.novabackup");
        match fs::hard_link(&path,dest.join(&file)) {
            Ok(()) => { if let Err(e)=fs::remove_file(&path) { eprintln!("backup: remove temporary archive: {e}"); } File::open(dest).and_then(|f|f.sync_all()).map_err(|e| { log("sync destination", e); BackupError::Io })?; return Ok((BackupInfo { file,bytes,created_at:now,kind },collected.warnings)); }
            Err(e) if e.kind()==io::ErrorKind::AlreadyExists => (), Err(e) => { log(&format!("link {file}"), e); return Err(BackupError::Io) }, 
        }
    }
    Err(BackupError::Io)
}
fn parse_name(name: &str) -> Option<(i64,Kind)> {
    let name=name.strip_prefix("nova-")?.strip_suffix(".novabackup")?;
    let bytes=name.as_bytes(); if bytes.len()<20 || bytes.get(8)!=Some(&b'-') || bytes.get(15)!=Some(&b'-') || !bytes[..15].iter().enumerate().all(|(i,b)|i==8 || b.is_ascii_digit()) { return None; }
    let date=std::str::from_utf8(&bytes[..15]).ok()?; let rest=std::str::from_utf8(&bytes[16..]).ok()?;
    let (label,suffix)=match rest.split_once('-') { Some((a,b))=>(a,Some(b)), None=>(rest,None) };
    if suffix.is_some_and(|s| !matches!(s,"2"|"3"|"4"|"5"|"6"|"7"|"8"|"9")) { return None; }
    let kind=match label { "auto"=>Kind::Automatic,"manual"=>Kind::Manual,_=>return None };
    let date=chrono::NaiveDateTime::parse_from_str(date,"%Y%m%d-%H%M%S").ok()?.and_utc().timestamp(); Some((date,kind))
}
pub(crate) fn list(dest: &Path) -> io::Result<Vec<BackupInfo>> {
    let entries=match fs::read_dir(dest) { Ok(v)=>v, Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(vec![]), Err(e)=>return Err(e) };
    let mut result=Vec::new();
    for entry in entries { let entry=entry?; let name=entry.file_name(); let Some(name)=name.to_str() else { continue }; let Some((created_at,kind))=parse_name(name) else { continue }; let meta=fs::symlink_metadata(entry.path())?; if meta.is_file() { result.push(BackupInfo { file:name.to_owned(),bytes:meta.len(),created_at,kind }); } }
    result.sort_by(|a,b|b.created_at.cmp(&a.created_at).then_with(||a.file.cmp(&b.file))); Ok(result)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::{fs, io::Read, os::unix::fs::{symlink, PermissionsExt}};
    pub(in crate::services::backup) const PASS: &str = "correct horse battery staple";
    pub(in crate::services::backup) const NOW: i64 = 1700000000;
    pub(in crate::services::backup) fn enough(_: &Path) -> io::Result<(u64,u64)> { Ok((10_000_000_000, 20_000_000_000)) }
    pub(in crate::services::backup) fn fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf, BackupKeys) {
        let t = tempfile::tempdir().unwrap(); let state = t.path().join("state"); let dest = t.path().join("dest"); fs::create_dir(&state).unwrap();
        rusqlite::Connection::open(state.join("core.db")).unwrap().execute_batch("PRAGMA user_version=42; CREATE TABLE t(x)").unwrap();
        let keys = BackupKeys::create_test(PASS).unwrap(); (t,state,dest,keys)
    }
    #[test] fn estimate_includes_wals_and_trusted_paths() {
        let (_t,state,_dest,_keys)=fixture();
        let before=estimate(&state).unwrap();
        fs::write(state.join("core.db-wal"), b"wal").unwrap();
        let memory=state.join("brain/root/.engram-brain"); fs::create_dir_all(&memory).unwrap();
        fs::write(memory.join("engram.db-wal"), b"memory-wal").unwrap();
        fs::write(state.join("settings.json"), b"settings").unwrap();
        assert_eq!(estimate(&state).unwrap(),before+3+10+8);
    }
    #[test] fn estimate_limits_are_per_tree() {
        let (_t,state,_dest,_keys)=fixture();
        let work=state.join("brain/root/work"); fs::create_dir_all(&work).unwrap();
        fs::write(work.join("a"), b"a").unwrap(); fs::write(work.join("b"), b"b").unwrap();
        assert!(estimate_with_limit(&state, 2).is_ok());
        let trusted=state.join("ca"); fs::create_dir(&trusted).unwrap();
        fs::write(trusted.join("a"), b"a").unwrap(); fs::write(trusted.join("b"), b"b").unwrap();
        assert_eq!(estimate_with_limit(&state, 2), Err(BackupError::Files));
    }
    #[test] fn unreadable_work_creates_incomplete_backup() {
        let (_t,state,dest,keys)=fixture(); let dir=state.join("brain/root/work/locked"); fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir,fs::Permissions::from_mode(0)).unwrap();
        if fs::read_dir(&dir).is_ok() { fs::set_permissions(&dir,fs::Permissions::from_mode(0o700)).unwrap(); return; }
        let result=create(&state,&keys,&dest,Kind::Manual,NOW,&enough);
        fs::set_permissions(&dir,fs::Permissions::from_mode(0o700)).unwrap();
        let (info,warnings)=result.unwrap(); assert!(warnings.contains(&Warning::Incomplete("brain/root/work")));
        let mut gz=Vec::new(); super::super::seal::open(PASS,fs::File::open(dest.join(info.file)).unwrap(),&mut gz).unwrap();
        let mut tar=tar::Archive::new(flate2::read::GzDecoder::new(&gz[..]));
        assert!(tar.entries().unwrap().any(|e| e.unwrap().path().unwrap().as_ref()==Path::new("core.db")));
    }
    #[test] fn success_and_manifest() {
        let (_t,state,dest,keys)=fixture(); let (info,warnings)=create(&state,&keys,&dest,Kind::Automatic,NOW,&enough).unwrap();
        assert_eq!(info.file,"nova-20231114-221320-auto.novabackup"); assert_eq!(info.created_at,NOW); assert_eq!(info.kind,Kind::Automatic); assert!(warnings.is_empty());
        let path=dest.join(&info.file); assert_eq!(fs::read_dir(&dest).unwrap().count(),1); assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777,0o600); assert_eq!(info.bytes,fs::metadata(&path).unwrap().len());
        let mut gz=Vec::new(); super::super::seal::open(PASS,fs::File::open(path).unwrap(),&mut gz).unwrap();
        let mut tar=tar::Archive::new(flate2::read::GzDecoder::new(&gz[..])); let mut entries=tar.entries().unwrap(); let mut manifest=String::new(); entries.next().unwrap().unwrap().read_to_string(&mut manifest).unwrap(); assert_eq!(serde_json::from_str::<serde_json::Value>(&manifest).unwrap()["schema"],42);
    }
    #[test] fn no_space_and_missing_database() {
        let (_t,state,dest,keys)=fixture(); assert_eq!(create(&state,&keys,&dest,Kind::Manual,NOW,&|_|Ok((0,100))).unwrap_err(),BackupError::NoSpace); assert_eq!(fs::read_dir(&dest).unwrap().count(),0);
        fs::remove_file(state.join("core.db")).unwrap(); assert_eq!(create(&state,&keys,&dest,Kind::Manual,NOW,&enough).unwrap_err(),BackupError::Database); assert_eq!(fs::read_dir(&dest).unwrap().count(),0);
    }
    #[test] fn partial_cleanup_and_collisions() {
        let (t,state,dest,keys)=fixture(); fs::create_dir(&dest).unwrap(); let partial=".partial-0123456789abcdef0123456789abcdef"; fs::create_dir(dest.join(partial)).unwrap(); let target=t.path().join("outside"); fs::create_dir(&target).unwrap(); let link=".partial-1123456789abcdef0123456789abcdef"; symlink(&target,dest.join(link)).unwrap(); fs::create_dir(dest.join("normal")).unwrap();
        let (one,_)=create(&state,&keys,&dest,Kind::Manual,NOW,&enough).unwrap(); let (two,_)=create(&state,&keys,&dest,Kind::Manual,NOW,&enough).unwrap(); assert_eq!(one.file,"nova-20231114-221320-manual.novabackup"); assert_eq!(two.file,"nova-20231114-221320-manual-2.novabackup"); assert!(!dest.join(partial).exists()); assert!(fs::symlink_metadata(dest.join(link)).unwrap().file_type().is_symlink()); assert!(target.is_dir()); assert!(dest.join("normal").is_dir());
    }
    #[test] fn listing_filters_and_sorts() {
        let (_t,state,dest,keys)=fixture(); assert!(list(&dest).unwrap().is_empty()); let (old,_)=create(&state,&keys,&dest,Kind::Automatic,NOW,&enough).unwrap(); let (new,_)=create(&state,&keys,&dest,Kind::Manual,NOW+1,&enough).unwrap(); fs::write(dest.join("nova-20231114-221320-auto-10.novabackup"),b"x").unwrap(); fs::write(dest.join("foreign"),b"x").unwrap(); symlink(dest.join(&old.file),dest.join("nova-20231114-221322-auto.novabackup")).unwrap(); let found=list(&dest).unwrap(); assert_eq!(found.iter().map(|x|x.file.as_str()).collect::<Vec<_>>(),vec![new.file.as_str(),old.file.as_str()]); assert_eq!(found[0].created_at,NOW+1); assert_eq!(found[0].kind,Kind::Manual);
    }
}
