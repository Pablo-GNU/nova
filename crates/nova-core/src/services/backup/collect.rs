use std::{fs, io::{self, Read}, os::unix::fs::DirBuilderExt, path::Path};
use sha2::{Digest, Sha256};
use super::{database::{self, DbError, Retry}, tree::{self, Entry, Limits}};

pub(crate) struct Collected { pub files: Vec<Entry>, pub excluded: Vec<String>, pub skipped: u64, pub warnings: Vec<Warning> }
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Warning { MemoryBusy, MemoryUnreadable, Incomplete(&'static str) }
impl Warning {
    pub(crate) fn code(&self) -> String { match self { Self::MemoryBusy => "memory_busy".into(), Self::MemoryUnreadable => "memory_unreadable".into(), Self::Incomplete(path) => format!("incomplete:{path}") } }
}
#[derive(Debug)]
pub(crate) enum CollectError { Database, Tree, Io }
impl std::fmt::Display for CollectError { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{:?}", self) } }

pub(super) const PATHS: &[&str] = &[
    "secrets.key", "ca", "server", "web", "pwa", "settings.json", "speech.json",
    "brain/skills", "brain/skills-disabled",
    "brain/root/.gentle-shell/config", "brain/root/.engram-brain/.instance-id",
    "brain/root/.gentle-shell/agent/auth.json", "brain/root/.gentle-shell/agent/mcp-auth.json",
    "brain/root/.gentle-shell/agent/settings.json", "brain/root/.gentle-shell/agent/subagents.json",
    "brain/root/.gentle-shell/agent/trust.json", "brain/root/.gentle-shell/agent/models.json",
];
pub(super) const AGENT_PATHS: &[&str] = &[
    "brain/root/sessions", "brain/root/work", "brain/root/.agents/skills",
    "brain/root/.gentle-shell/agent/skills", "brain/root/.gentle-shell/agent/agents",
];
const MEMORY: &str = "brain/root/.engram-brain/engram.db";
fn log<E: std::fmt::Display>(stage: &str, error: E) -> E { eprintln!("backup: {stage}: {error}"); error }
fn entry(path: &Path, name: &str) -> Result<Entry, CollectError> {
    let mut file = fs::File::open(path).map_err(|e| { log(&format!("open {name}"), e); CollectError::Io })?;
    let mut hash = Sha256::new(); let mut bytes = 0u64; let mut buf = [0; 65536];
    loop { let n = file.read(&mut buf).map_err(|e| { log(&format!("read {name}"), e); CollectError::Io })?; if n == 0 { break; } hash.update(&buf[..n]); bytes = bytes.checked_add(n as u64).ok_or(CollectError::Io)?; }
    Ok(Entry { path: name.to_owned(), bytes, sha256: format!("{:x}", hash.finalize()) })
}
pub(crate) fn collect(state: &Path, staging: &Path, scratch: &Path) -> Result<Collected, CollectError> {
    collect_with_limits(state, staging, scratch, &Limits::default())
}
fn collect_with_limits(state: &Path, staging: &Path, scratch: &Path, limits: &Limits) -> Result<Collected, CollectError> {
    let scratch_real = fs::canonicalize(scratch).map_err(|e| { log("scratch", e); CollectError::Io })?;
    let staging_real = fs::canonicalize(staging).map_err(|e| { log("staging", e); CollectError::Io })?;
    if scratch_real.starts_with(&staging_real) { return Err(CollectError::Io); }
    let mut result = Collected { files: Vec::new(), excluded: Vec::new(), skipped: 0, warnings: Vec::new() };
    let core = staging.join("core.db");
    database::copy_trusted(&state.join("core.db"), &core).map_err(|e| { log("database core.db", e); CollectError::Database })?;
    result.files.push(entry(&core, "core.db")?);
    let skip = |p: &str| p == "server/renew.lock" || p == "pwa/files";
    for path in PATHS { tree::copy(state, path, staging, &skip, limits, &mut result.files, &mut result.skipped).map_err(|e| { eprintln!("backup: collect {path}: {e:?}"); CollectError::Tree })?; }
    for &path in AGENT_PATHS {
        let count = result.files.len(); let skipped = result.skipped;
        if let Err(e) = tree::copy(state, path, staging, &skip, limits, &mut result.files, &mut result.skipped) {
            eprintln!("backup: collect {path}: {e:?}");
            let free = super::archive::disk_space(staging).map_err(|e| { log("disk space", e); CollectError::Io })?.0;
            let target = staging.join(path);
            match fs::symlink_metadata(&target) {
                Ok(meta) if meta.is_dir() => fs::remove_dir_all(&target).map_err(|e| { log(&format!("remove {path}"), e); CollectError::Io })?,
                Ok(_) => fs::remove_file(&target).map_err(|e| { log(&format!("remove {path}"), e); CollectError::Io })?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => { log(&format!("metadata {path}"), e); return Err(CollectError::Io) },
            }
            result.files.truncate(count); result.skipped = skipped;
            if free < 64 * 1024 * 1024 { return Err(CollectError::Io); }
            result.warnings.push(Warning::Incomplete(path));
        }
    }
    let dest = staging.join(MEMORY);
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dest.parent().ok_or(CollectError::Io)?).map_err(|e| { log("create memory directory", e); CollectError::Io })?;
    match database::copy_hostile(state, "brain/root/.engram-brain", "engram.db", scratch, &dest, Retry::default()) {
        Ok(()) => result.files.push(entry(&dest, MEMORY)?),
        Err(DbError::Missing) => (),
        Err(DbError::Busy) => result.warnings.push(Warning::MemoryBusy),
        Err(DbError::Unreadable) => result.warnings.push(Warning::MemoryUnreadable),
        Err(e @ DbError::Io) => { log(&format!("database {MEMORY}"), e); return Err(CollectError::Io) },
    }
    for item in fs::read_dir(state).map_err(|e| { log("read state", e); CollectError::Io })? {
        let name = item.map_err(|e| { log("read state entry", e); CollectError::Io })?.file_name().into_string().map_err(|_| { log("state entry", "non-UTF-8 name"); CollectError::Io })?;
        if !matches!(name.as_str(), "core.db" | "secrets.key" | "ca" | "server" | "web" | "pwa" | "settings.json" | "speech.json" | "brain") { result.excluded.push(name); }
    }
    match fs::symlink_metadata(state.join("brain/root/.gentle-shell")) {
        Ok(_) => result.excluded.push("brain/root/.gentle-shell (runtime)".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => { log("metadata brain/root/.gentle-shell", e); return Err(CollectError::Io) },
    }
    result.files.sort_by(|a,b| a.path.cmp(&b.path)); result.excluded.sort();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink, path::Path};
    use sha2::{Digest, Sha256};

    const ITEMS: &[&str] = &[
        "secrets.key", "ca/cert", "server/cert", "web/key", "pwa/key", "settings.json", "speech.json",
        "brain/skills/approved/SKILL.md", "brain/skills-disabled/disabled/SKILL.md",
        "brain/root/sessions/session", "brain/root/work/workfile", "brain/root/.agents/skills/skill",
        "brain/root/.gentle-shell/config/config", "brain/root/.engram-brain/.instance-id",
        "brain/root/.gentle-shell/agent/auth.json", "brain/root/.gentle-shell/agent/mcp-auth.json",
        "brain/root/.gentle-shell/agent/settings.json", "brain/root/.gentle-shell/agent/subagents.json",
        "brain/root/.gentle-shell/agent/trust.json", "brain/root/.gentle-shell/agent/models.json",
        "brain/root/.gentle-shell/agent/skills/skill", "brain/root/.gentle-shell/agent/agents/agent",
    ];
    fn put(root: &Path, path: &str) { let p=root.join(path); fs::create_dir_all(p.parent().unwrap()).unwrap(); fs::write(p, path).unwrap(); }
    fn fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let t=tempfile::tempdir().unwrap(); let state=t.path().join("state"); let staging=t.path().join("staging");
        fs::create_dir(&state).unwrap(); fs::create_dir(&staging).unwrap();
        for p in ITEMS { put(&state,p); }
        for p in ["server/renew.lock", "pwa/files/received", "core.db.bak", "other/file", "brain/root/.gentle-shell/runtime/socket", "brain/sealed/private"] { put(&state,p); }
        rusqlite::Connection::open(state.join("core.db")).unwrap().execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES(42)").unwrap();
        rusqlite::Connection::open(state.join("brain/root/.engram-brain/engram.db")).unwrap().execute_batch("CREATE TABLE t(x)").unwrap();
        (t,state,staging)
    }
    #[test] fn agent_limit_round_trip_and_trusted_failure() {
        let (t,state,staging)=fixture(); let scratch=t.path().join("scratch"); fs::create_dir(&scratch).unwrap();
        let path="brain/root/sessions"; put(&state, &format!("{path}/a")); fs::write(state.join(format!("{path}/z")), vec![0; 128]).unwrap();
        let limits=Limits { file_bytes: 64, ..Limits::default() };
        let result=collect_with_limits(&state,&staging,&scratch,&limits).unwrap();
        assert_eq!(result.warnings,[Warning::Incomplete(path)]); assert!(!staging.join(path).exists());
        assert!(!result.files.iter().any(|e| e.path.starts_with(path)));
        assert!(result.files.iter().any(|e| e.path=="core.db")); assert!(result.files.iter().any(|e| e.path=="secrets.key"));
        let archive=t.path().join("archive"); let mut out=fs::OpenOptions::new().read(true).write(true).create_new(true).open(&archive).unwrap();
        let keys=super::super::seal::BackupKeys::create_test("correct horse battery staple").unwrap();
        let meta=super::super::pack::Meta { created_at: 123, schema: 0, excluded: &result.excluded, skipped: result.skipped, warnings: &result.warnings };
        super::super::pack::pack(&staging,&result.files,&meta,&keys,&mut out).unwrap(); drop(out);
        let restored=t.path().join("restored"); let info=super::super::extract::extract("correct horse battery staple",&archive,&restored,42).unwrap();
        assert_eq!(info.warnings,[format!("incomplete:{path}")]); assert!(restored.join("core.db").exists()); assert!(restored.join("secrets.key").exists()); assert!(!restored.join(path).exists());
        let staging2=t.path().join("staging2"); fs::create_dir(&staging2).unwrap(); fs::write(state.join("ca/cert"),vec![0;128]).unwrap();
        assert!(matches!(collect_with_limits(&state,&staging2,&scratch,&limits),Err(CollectError::Tree)));
    }
    #[test] fn memory_local_io_is_fatal() {
        let (t,state,staging)=fixture(); let scratch=t.path().join("scratch"); fs::create_dir(&scratch).unwrap();
        fs::create_dir(scratch.join("raw.db")).unwrap();
        assert!(matches!(collect(&state,&staging,&scratch),Err(CollectError::Io)));
    }
    #[test] fn complete_inventory_and_hashes() {
        let (t,state,staging)=fixture(); let scratch=t.path().join("scratch"); fs::create_dir(&scratch).unwrap(); let result=collect(&state,&staging,&scratch).unwrap();
        let mut expected=ITEMS.to_vec(); expected.extend(["core.db", "brain/root/.engram-brain/engram.db"]); expected.sort();
        assert_eq!(result.files.iter().map(|e|e.path.as_str()).collect::<Vec<_>>(),expected);
        assert_eq!(result.excluded,["brain/root/.gentle-shell (runtime)","core.db.bak","other"]);
        assert_eq!(result.skipped,2); assert!(result.warnings.is_empty());
        for entry in result.files { let bytes=fs::read(staging.join(&entry.path)).unwrap(); assert_eq!(entry.bytes,bytes.len() as u64); assert_eq!(entry.sha256,format!("{:x}",Sha256::digest(&bytes))); }
        assert!(!staging.join("pwa/files").exists()); assert!(!staging.join("server/renew.lock").exists()); assert!(!staging.join("brain/sealed").exists());
    }
    #[test] fn skills_restore_and_required_failures() {
        let (t,state,staging)=fixture(); let scratch=t.path().join("scratch"); fs::create_dir(&scratch).unwrap();
        let result=collect(&state,&staging,&scratch).unwrap();
        let archive=t.path().join("archive"); let mut out=fs::OpenOptions::new().read(true).write(true).create_new(true).open(&archive).unwrap();
        let keys=super::super::seal::BackupKeys::create_test("correct horse battery staple").unwrap();
        let meta=super::super::pack::Meta { created_at: 123, schema: 0, excluded: &result.excluded, skipped: result.skipped, warnings: &result.warnings };
        super::super::pack::pack(&staging,&result.files,&meta,&keys,&mut out).unwrap(); drop(out);
        let restored=t.path().join("restored"); super::super::extract::extract("correct horse battery staple",&archive,&restored,42).unwrap();
        for path in ["brain/skills/approved/SKILL.md", "brain/skills-disabled/disabled/SKILL.md"] {
            assert_eq!(fs::read(state.join(path)).unwrap(),fs::read(restored.join(path)).unwrap());
        }
        assert!(!restored.join("brain/sealed").exists());
        for path in ["brain/skills/approved/SKILL.md", "brain/skills-disabled/disabled/SKILL.md"] {
            fs::write(state.join(path),vec![0;128]).unwrap();
            let dest=t.path().join(path.replace('/', "_")); fs::create_dir(&dest).unwrap();
            let limits=Limits { file_bytes: 64, ..Limits::default() };
            assert!(matches!(collect_with_limits(&state,&dest,&scratch,&limits),Err(CollectError::Tree)),"{path}");
            fs::write(state.join(path),path).unwrap();
        }
    }
    #[test] fn absent_skills_are_optional() {
        let t=tempfile::tempdir().unwrap(); let state=t.path().join("state"); let staging=t.path().join("staging"); let scratch=t.path().join("scratch");
        fs::create_dir(&state).unwrap(); fs::create_dir(&staging).unwrap(); fs::create_dir(&scratch).unwrap();
        rusqlite::Connection::open(state.join("core.db")).unwrap().execute_batch("CREATE TABLE t(x)").unwrap();
        let result=collect(&state,&staging,&scratch).unwrap(); assert!(result.warnings.is_empty());
        assert!(!result.files.iter().any(|e| e.path.starts_with("brain/skills")));
    }
    #[test] fn links_and_missing_core() {
        let (t,state,staging)=fixture(); fs::rename(state.join("brain/root/work"),t.path().join("outside")).unwrap(); symlink(t.path().join("outside"),state.join("brain/root/work")).unwrap();
        fs::remove_file(state.join("brain/root/.engram-brain/engram.db")).unwrap(); symlink(state.join("core.db"),state.join("brain/root/.engram-brain/engram.db")).unwrap();
        let scratch=t.path().join("scratch"); fs::create_dir(&scratch).unwrap(); let result=collect(&state,&staging,&scratch).unwrap(); assert_eq!(result.warnings,[Warning::MemoryUnreadable]); assert!(!result.files.iter().any(|e|e.path.starts_with("brain/root/work") || e.path.ends_with("engram.db"))); assert!(result.files.iter().any(|e|e.path=="core.db"));
        let missing=t.path().join("missing"); let dest=t.path().join("dest"); fs::create_dir(&missing).unwrap(); fs::create_dir(&dest).unwrap(); assert!(collect(&missing,&dest,&scratch).is_err());
    }
}
