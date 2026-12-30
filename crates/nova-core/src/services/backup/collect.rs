use std::{fs, io::{self, Read}, os::unix::fs::DirBuilderExt, path::{Path, PathBuf}};
use sha2::{Digest, Sha256};
use super::{database::{self, DbError, Retry}, tree::{self, Entry, Limits}};

pub(crate) struct Collected { pub files: Vec<Entry>, pub excluded: Vec<String>, pub skipped: u64, pub warnings: Vec<Warning> }
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Warning { MemoryBusy, MemoryUnreadable }
#[derive(Debug)]
pub(crate) enum CollectError { Database, Tree, Io }
impl std::fmt::Display for CollectError { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{:?}", self) } }

const PATHS: &[&str] = &[
    "secrets.key", "ca", "server", "web", "pwa", "settings.json", "speech.json",
    "brain/root/sessions", "brain/root/work", "brain/root/.agents/skills",
    "brain/root/.gentle-shell/config", "brain/root/.engram-brain/.instance-id",
    "brain/root/.gentle-shell/agent/auth.json", "brain/root/.gentle-shell/agent/mcp-auth.json",
    "brain/root/.gentle-shell/agent/settings.json", "brain/root/.gentle-shell/agent/subagents.json",
    "brain/root/.gentle-shell/agent/trust.json", "brain/root/.gentle-shell/agent/models.json",
    "brain/root/.gentle-shell/agent/skills", "brain/root/.gentle-shell/agent/agents",
];
const MEMORY: &str = "brain/root/.engram-brain/engram.db";
fn entry(path: &Path, name: &str) -> Result<Entry, CollectError> {
    let mut file = fs::File::open(path).map_err(|_| CollectError::Io)?;
    let mut hash = Sha256::new(); let mut bytes = 0u64; let mut buf = [0; 65536];
    loop { let n = file.read(&mut buf).map_err(|_| CollectError::Io)?; if n == 0 { break; } hash.update(&buf[..n]); bytes = bytes.checked_add(n as u64).ok_or(CollectError::Io)?; }
    Ok(Entry { path: name.to_owned(), bytes, sha256: format!("{:x}", hash.finalize()) })
}
struct Scratch(PathBuf);
impl Scratch {
    fn new(staging: &Path) -> Result<Self, CollectError> {
        let base = std::env::temp_dir();
        let base_real = fs::canonicalize(&base).map_err(|_| CollectError::Io)?;
        let staging_real = fs::canonicalize(staging).map_err(|_| CollectError::Io)?;
        if base_real.starts_with(&staging_real) { return Err(CollectError::Io); }
        let mut random = [0u8; 16]; getrandom::fill(&mut random).map_err(|_| CollectError::Io)?;
        let name = random.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let path = base.join(format!("nova-backup-{name}"));
        fs::DirBuilder::new().mode(0o700).create(&path).map_err(|_| CollectError::Io)?;
        Ok(Self(path))
    }
}
impl Drop for Scratch { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

pub(crate) fn collect(state: &Path, staging: &Path) -> Result<Collected, CollectError> {
    let mut result = Collected { files: Vec::new(), excluded: Vec::new(), skipped: 0, warnings: Vec::new() };
    let core = staging.join("core.db");
    database::copy_trusted(&state.join("core.db"), &core).map_err(|_| CollectError::Database)?;
    result.files.push(entry(&core, "core.db")?);
    let skip = |p: &str| p == "server/renew.lock" || p == "pwa/files";
    let limits = Limits::default();
    for path in PATHS { tree::copy(state, path, staging, &skip, &limits, &mut result.files, &mut result.skipped).map_err(|_| CollectError::Tree)?; }
    let dest = staging.join(MEMORY);
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dest.parent().ok_or(CollectError::Io)?).map_err(|_| CollectError::Io)?;
    let scratch = Scratch::new(staging)?;
    match database::copy_hostile(state, "brain/root/.engram-brain", "engram.db", &scratch.0, &dest, Retry::default()) {
        Ok(()) => result.files.push(entry(&dest, MEMORY)?),
        Err(DbError::Missing) => (),
        Err(DbError::Busy) => result.warnings.push(Warning::MemoryBusy),
        Err(DbError::Unreadable | DbError::Io) => result.warnings.push(Warning::MemoryUnreadable),
    }
    for item in fs::read_dir(state).map_err(|_| CollectError::Io)? {
        let name = item.map_err(|_| CollectError::Io)?.file_name().into_string().map_err(|_| CollectError::Io)?;
        if !matches!(name.as_str(), "core.db" | "secrets.key" | "ca" | "server" | "web" | "pwa" | "settings.json" | "speech.json" | "brain") { result.excluded.push(name); }
    }
    match fs::symlink_metadata(state.join("brain/root/.gentle-shell")) {
        Ok(_) => result.excluded.push("brain/root/.gentle-shell (runtime)".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(_) => return Err(CollectError::Io),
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
        for p in ["server/renew.lock", "pwa/files/received", "core.db.bak", "other/file", "brain/root/.gentle-shell/runtime/socket"] { put(&state,p); }
        rusqlite::Connection::open(state.join("core.db")).unwrap().execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES(42)").unwrap();
        rusqlite::Connection::open(state.join("brain/root/.engram-brain/engram.db")).unwrap().execute_batch("CREATE TABLE t(x)").unwrap();
        (t,state,staging)
    }
    #[test] fn complete_inventory_and_hashes() {
        let (_t,state,staging)=fixture(); let result=collect(&state,&staging).unwrap();
        let mut expected=ITEMS.to_vec(); expected.extend(["core.db", "brain/root/.engram-brain/engram.db"]); expected.sort();
        assert_eq!(result.files.iter().map(|e|e.path.as_str()).collect::<Vec<_>>(),expected);
        assert_eq!(result.excluded,["brain/root/.gentle-shell (runtime)","core.db.bak","other"]);
        assert_eq!(result.skipped,2); assert!(result.warnings.is_empty());
        for entry in result.files { let bytes=fs::read(staging.join(&entry.path)).unwrap(); assert_eq!(entry.bytes,bytes.len() as u64); assert_eq!(entry.sha256,format!("{:x}",Sha256::digest(&bytes))); }
        assert!(!staging.join("pwa/files").exists()); assert!(!staging.join("server/renew.lock").exists());
    }
    #[test] fn links_and_missing_core() {
        let (t,state,staging)=fixture(); fs::rename(state.join("brain/root/work"),t.path().join("outside")).unwrap(); symlink(t.path().join("outside"),state.join("brain/root/work")).unwrap();
        fs::remove_file(state.join("brain/root/.engram-brain/engram.db")).unwrap(); symlink(state.join("core.db"),state.join("brain/root/.engram-brain/engram.db")).unwrap();
        let result=collect(&state,&staging).unwrap(); assert_eq!(result.warnings,[Warning::MemoryUnreadable]); assert!(!result.files.iter().any(|e|e.path.starts_with("brain/root/work") || e.path.ends_with("engram.db"))); assert!(result.files.iter().any(|e|e.path=="core.db"));
        let missing=t.path().join("missing"); let dest=t.path().join("dest"); fs::create_dir(&missing).unwrap(); fs::create_dir(&dest).unwrap(); assert!(collect(&missing,&dest).is_err());
    }
}
