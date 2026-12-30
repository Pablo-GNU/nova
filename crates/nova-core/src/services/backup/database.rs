use std::{path::Path, time::Duration};
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DbError { Missing, Busy, Unreadable, Io }
impl std::fmt::Display for DbError { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{:?}", self) } }
pub(crate) struct Retry { pub attempts: u32, pub delay: Duration }
impl Default for Retry { fn default() -> Self { Self { attempts: 5, delay: Duration::from_millis(200) } } }
use std::{fs::{self, File, OpenOptions}, io::{self, Read}, os::unix::fs::{MetadataExt, PermissionsExt}, path::Component};
use rusqlite::{Connection, OpenFlags};
use crate::brain_fs::BrainRoot;

fn sql_error(error: rusqlite::Error) -> DbError {
    match error.sqlite_error_code() {
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => DbError::Busy,
        Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase) => DbError::Unreadable,
        _ => DbError::Io,
    }
}
fn input_error(error: io::Error) -> DbError {
    match error.kind() {
        io::ErrorKind::NotFound => DbError::Missing,
        io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData => DbError::Unreadable,
        _ if matches!(error.raw_os_error(), Some(20 | 40)) => DbError::Unreadable,
        _ => DbError::Io,
    }
}
fn open_db(path: &Path, flags: OpenFlags) -> Result<Connection, DbError> {
    let db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(sql_error)?;
    db.busy_timeout(Duration::from_secs(5)).map_err(sql_error)?;
    Ok(db)
}
fn vacuum(db: &Connection, dest: &Path) -> Result<(), DbError> {
    // SQLite refuses an existing nonempty destination. Guard even an empty one.
    if fs::symlink_metadata(dest).is_ok() { return Err(DbError::Io); }
    let result = (|| {
        let path = dest.to_str().ok_or(DbError::Io)?;
        db.execute("VACUUM INTO ?1", [path]).map_err(sql_error)?;
        let check = open_db(dest, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let value: String = check.query_row("PRAGMA integrity_check", [], |row| row.get(0)).map_err(sql_error)?;
        if value != "ok" { return Err(DbError::Unreadable); }
        drop(check);
        let file = OpenOptions::new().read(true).write(true).open(dest).map_err(|_| DbError::Io)?;
        file.set_permissions(fs::Permissions::from_mode(0o600)).map_err(|_| DbError::Io)?;
        file.sync_all().map_err(|_| DbError::Io)
    })();
    if result.is_err() { let _ = fs::remove_file(dest); }
    result
}
/// Trusted location: consistent copy of a live database.
pub(crate) fn copy_trusted(source: &Path, dest: &Path) -> Result<(), DbError> {
    let parent = source.parent().ok_or(DbError::Missing)?;
    let parent = fs::canonicalize(if parent.as_os_str().is_empty() { Path::new(".") } else { parent }).map_err(input_error)?;
    let source = parent.join(source.file_name().ok_or(DbError::Missing)?);
    fs::metadata(&source).map_err(input_error)?;
    let db = open_db(&source, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    vacuum(&db, dest)
}
#[derive(PartialEq, Eq)]
struct Stamp(u64, u64, u64, i64, i64);
fn stamp(file: &File) -> Result<Stamp, DbError> {
    let m = file.metadata().map_err(|_| DbError::Io)?;
    Ok(Stamp(m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
}
fn optional(root: &BrainRoot, path: &Path) -> Result<Option<File>, DbError> {
    match root.open_file(path) { Ok(f) => Ok(Some(f)), Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None), Err(e) => Err(input_error(e)) }
}
fn copy_raw(file: &mut File, path: &Path, size: u64) -> Result<(), DbError> {
    const MAX: u64 = 2 * 1024 * 1024 * 1024;
    if size > MAX { return Err(DbError::Unreadable); }
    let mut out = OpenOptions::new().write(true).create_new(true).open(path).map_err(|_| DbError::Io)?;
    let count = io::copy(&mut file.take(MAX + 1), &mut out).map_err(|_| DbError::Io)?;
    if count > MAX { return Err(DbError::Unreadable); }
    Ok(())
}
fn cleanup(scratch: &Path) {
    for name in ["raw.db", "raw.db-wal", "raw.db-shm"] { let _ = fs::remove_file(scratch.join(name)); }
}
pub(crate) fn copy_hostile(root: &Path, rel_dir: &str, name: &str, scratch: &Path, dest: &Path, retry: Retry) -> Result<(), DbError> {
    copy_hostile_inner(root, rel_dir, name, scratch, dest, retry, || {})
}
fn copy_hostile_inner(root: &Path, rel_dir: &str, name: &str, scratch: &Path, dest: &Path, retry: Retry, mut after_copy: impl FnMut()) -> Result<(), DbError> {
    let result = (|| {
        if Path::new(name).components().count() != 1 || !matches!(Path::new(name).components().next(), Some(Component::Normal(_))) { return Err(DbError::Unreadable); }
        let root = BrainRoot::open(root).map_err(input_error)?;
        let db_path = Path::new(rel_dir).join(name);
        let wal_path = Path::new(rel_dir).join(format!("{name}-wal"));
        let journal_path = Path::new(rel_dir).join(format!("{name}-journal"));
        for attempt in 0..retry.attempts {
            if optional(&root, &journal_path)?.as_ref().map(stamp).transpose()?.is_some_and(|s| s.2 > 0) {
                if attempt + 1 < retry.attempts { std::thread::sleep(retry.delay); }
                continue;
            }
            let mut db = root.open_file(&db_path).map_err(input_error)?;
            let mut wal = optional(&root, &wal_path)?;
            let db_before = stamp(&db)?;
            let wal_before = wal.as_ref().map(stamp).transpose()?;
            copy_raw(&mut db, &scratch.join("raw.db"), db_before.2)?;
            if let (Some(wal), Some(before)) = (&mut wal, &wal_before) { copy_raw(wal, &scratch.join("raw.db-wal"), before.2)?; }
            after_copy();
            let db_after = stamp(&db)?;
            let wal_after = wal.as_ref().map(stamp).transpose()?;
            let fresh_db = optional(&root, &db_path)?.as_ref().map(stamp).transpose()?;
            let fresh_wal = optional(&root, &wal_path)?.as_ref().map(stamp).transpose()?;
            let journal_busy = optional(&root, &journal_path)?.as_ref().map(stamp).transpose()?.is_some_and(|s| s.2 > 0);
            if !journal_busy && db_before == db_after && Some(db_before) == fresh_db && wal_before == wal_after && wal_before == fresh_wal {
                let connection = open_db(&scratch.join("raw.db"), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
                connection.execute_batch("PRAGMA trusted_schema=OFF").map_err(sql_error)?;
                return vacuum(&connection, dest);
            }
            cleanup(scratch);
            if attempt + 1 < retry.attempts { std::thread::sleep(retry.delay); }
        }
        Err(DbError::Busy)
    })();
    cleanup(scratch);
    result
}

#[cfg(test)]
mod tests {
 use super::*;
 use std::{fs, os::unix::fs::{symlink, PermissionsExt}};
 use rusqlite::Connection;
 #[test] fn trusted_symlinked_parent_but_not_final_component() {
  let t=tempfile::tempdir().unwrap(); let real=t.path().join("real"); fs::create_dir(&real).unwrap();
  Connection::open(real.join("db")).unwrap().execute_batch("CREATE TABLE t(x)").unwrap();
  symlink(&real,t.path().join("alias")).unwrap();
  assert_eq!(copy_trusted(&t.path().join("alias/db"),&t.path().join("out")),Ok(()));
  symlink(real.join("db"),real.join("link")).unwrap();
  assert!(copy_trusted(&t.path().join("alias/link"),&t.path().join("out2")).is_err());
 }
 #[test] fn hostile_nonempty_journal_is_busy() {
  let t=tempfile::tempdir().unwrap(); let root=t.path().join("root"); let scratch=t.path().join("scratch");
  fs::create_dir(&root).unwrap(); fs::create_dir(&scratch).unwrap();
  Connection::open(root.join("engram.db")).unwrap().execute_batch("CREATE TABLE t(x)").unwrap();
  fs::write(root.join("engram.db-journal"),b"journal").unwrap(); let dest=t.path().join("out");
  assert_eq!(copy_hostile(&root,"","engram.db",&scratch,&dest,Retry { attempts: 2, delay: Duration::ZERO }),Err(DbError::Busy));
  assert!(!dest.exists()); assert_eq!(fs::read_dir(&scratch).unwrap().count(),0);
 }
 #[test] fn trusted_copy_and_errors() {
  let t=tempfile::tempdir().unwrap(); let source=t.path().join("db"); let dest=t.path().join("out");
  let db=Connection::open(&source).unwrap(); db.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES(42)").unwrap();
  copy_trusted(&source,&dest).unwrap(); assert_eq!(Connection::open(&dest).unwrap().query_row("SELECT x FROM t",[],|r| r.get::<_,i64>(0)).unwrap(),42);
  assert_eq!(fs::metadata(&dest).unwrap().permissions().mode() & 0o777,0o600);
  assert!(copy_trusted(&source,&dest).is_err()); assert_eq!(Connection::open(&dest).unwrap().query_row("SELECT x FROM t",[],|r|r.get::<_,i64>(0)).unwrap(),42);
  assert_eq!(copy_trusted(&t.path().join("missing"),&t.path().join("missing-out")),Err(DbError::Missing));
  fs::write(t.path().join("bad"),b"broken").unwrap(); assert_eq!(copy_trusted(&t.path().join("bad"),&t.path().join("bad-out")),Err(DbError::Unreadable)); assert!(!t.path().join("bad-out").exists());
 }
 #[test] fn trusted_concurrent_commits_are_consistent() {
  use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
  let t=tempfile::tempdir().unwrap(); let source=t.path().join("db");
  let db=Connection::open(&source).unwrap(); db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE a(x); CREATE TABLE b(x); INSERT INTO a VALUES(0); INSERT INTO b VALUES(0)").unwrap(); drop(db);
  let running=Arc::new(AtomicBool::new(true)); let flag=running.clone(); let path=source.clone();
  let worker=std::thread::spawn(move || { let db=Connection::open(path).unwrap(); while flag.load(Ordering::Relaxed) { db.execute_batch("BEGIN; UPDATE a SET x=x+1; UPDATE b SET x=x+1; COMMIT").unwrap(); } });
  for i in 0..5 { let dest=t.path().join(format!("copy{i}")); copy_trusted(&source,&dest).unwrap(); let copy=Connection::open(dest).unwrap(); let (a,b):(i64,i64)=copy.query_row("SELECT a.x,b.x FROM a,b",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap(); assert_eq!(a,b); }
  running.store(false,Ordering::Relaxed); worker.join().unwrap();
 }
 #[test] fn hostile_changes_on_every_attempt_are_busy_and_cleaned() {
  use std::io::Write;
  let t=tempfile::tempdir().unwrap(); let root=t.path().join("root"); let scratch=t.path().join("scratch");
  fs::create_dir(&root).unwrap(); fs::create_dir(&scratch).unwrap();
  let source=root.join("db"); fs::write(&source,b"initial").unwrap(); let dest=t.path().join("out"); let mut calls=0;
  let result=copy_hostile_inner(&root,"","db",&scratch,&dest,Retry { attempts: 3, delay: Duration::ZERO },|| { calls+=1; OpenOptions::new().append(true).open(&source).unwrap().write_all(b"x").unwrap(); });
  assert_eq!(result,Err(DbError::Busy)); assert_eq!(calls,3); assert!(!dest.exists()); assert_eq!(fs::read_dir(&scratch).unwrap().count(),0);
 }
 #[test] fn hostile_wal_and_rejections() {
  let t=tempfile::tempdir().unwrap(); let root=t.path().join("root"); let scratch=t.path().join("scratch"); fs::create_dir(&root).unwrap(); fs::create_dir(&scratch).unwrap(); fs::create_dir(root.join("d")).unwrap();
  let db=Connection::open(root.join("d/db")).unwrap(); db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE t(x); INSERT INTO t VALUES(42)").unwrap();
  let dest=t.path().join("out"); copy_hostile(&root,"d","db",&scratch,&dest,Retry::default()).unwrap();
  assert_eq!(Connection::open(&dest).unwrap().query_row("SELECT x FROM t",[],|r|r.get::<_,i64>(0)).unwrap(),42); assert_eq!(fs::metadata(&dest).unwrap().permissions().mode() & 0o777,0o600);
  symlink(root.join("d/db"),root.join("d/link")).unwrap(); assert_eq!(copy_hostile(&root,"d","link",&scratch,&t.path().join("out2"),Retry::default()),Err(DbError::Unreadable));
  fs::write(root.join("d/bad"),b"broken").unwrap(); assert_eq!(copy_hostile(&root,"d","bad",&scratch,&t.path().join("out3"),Retry::default()),Err(DbError::Unreadable));
  assert_eq!(fs::read_dir(&scratch).unwrap().count(),0);
 }
}
