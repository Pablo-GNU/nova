use std::path::Path;

#[derive(serde::Serialize)]
pub(crate) struct Entry { pub path: String, pub bytes: u64, pub sha256: String }
pub(crate) struct Limits { pub entries: usize, pub depth: usize, pub file_bytes: u64 }
impl Default for Limits { fn default() -> Self { Self { entries: 200_000, depth: 64, file_bytes: 2 * 1024 * 1024 * 1024 } } }
#[derive(Debug)] pub(crate) enum TreeError { Io, TooLarge, TooMany }
impl std::fmt::Display for TreeError { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{:?}", self) } }
use std::{ffi::OsStr, fs::File, io::{Read, Write}, os::{fd::{AsFd, OwnedFd}, unix::ffi::OsStrExt}, path::Component};
use rustix::fs::{self, Dir, FileType, Mode, OFlags};
use sha2::{Digest, Sha256};

const READ_FLAGS: OFlags = OFlags::RDONLY.union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC).union(OFlags::NONBLOCK);
const DIR_FLAGS: OFlags = READ_FLAGS.union(OFlags::DIRECTORY);

struct Copier<'a> {
    skip: &'a dyn Fn(&str) -> bool, limits: &'a Limits,
    out: &'a mut Vec<Entry>, skipped: &'a mut u64,
}
impl Copier<'_> {
    fn room(&self) -> Result<(), TreeError> {
        if (self.out.len() as u128) + (*self.skipped as u128) >= self.limits.entries as u128 { Err(TreeError::TooMany) } else { Ok(()) }
    }
    fn skipped(&mut self) -> Result<(), TreeError> { self.room()?; *self.skipped += 1; Ok(()) }
    fn open(&mut self, parent: impl AsFd, name: &OsStr, missing_ok: bool) -> Result<Option<OwnedFd>, TreeError> {
        match fs::openat(&parent, name, READ_FLAGS, Mode::empty()) {
            Ok(fd) => Ok(Some(fd)),
            Err(err) => {
                match fs::statat(&parent, name, fs::AtFlags::SYMLINK_NOFOLLOW) {
                    Err(rustix::io::Errno::NOENT) => if missing_ok { Ok(None) } else { self.skipped()?; Ok(None) },
                    Ok(st) if !matches!(FileType::from_raw_mode(st.st_mode), FileType::RegularFile | FileType::Directory) => { self.skipped()?; Ok(None) },
                    _ => { let _ = err; Err(TreeError::Io) }
                }
            }
        }
    }
    fn visit(&mut self, parent: &OwnedFd, name: &OsStr, dest: &OwnedFd, path: &str, depth: usize, missing_ok: bool) -> Result<(), TreeError> {
        if (self.skip)(path) { return self.skipped(); }
        let Some(fd) = self.open(parent, name, missing_ok)? else { return Ok(()); };
        let stat = fs::fstat(&fd).map_err(|_| TreeError::Io)?;
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory => {
                if depth > self.limits.depth { return Err(TreeError::TooLarge); }
                let target = directory(dest, name)?;
                let mut names = Vec::new();
                for entry in Dir::read_from(&fd).map_err(|_| TreeError::Io)? {
                    let entry = entry.map_err(|_| TreeError::Io)?;
                    let bytes = entry.file_name().to_bytes();
                    if bytes != b"." && bytes != b".." { names.push(bytes.to_vec()); }
                }
                names.sort();
                for name in names {
                    let Ok(text) = std::str::from_utf8(&name) else { self.skipped()?; continue; };
                    let child = format!("{path}/{text}");
                    self.visit(&fd, OsStr::from_bytes(&name), &target, &child, depth + 1, false)?;
                }
                Ok(())
            }
            FileType::RegularFile => {
                if depth > self.limits.depth { return Err(TreeError::TooLarge); }
                self.room()?;
                let target = fs::openat(dest, name, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::from_bits_truncate(0o600)).map_err(|_| TreeError::Io)?;
                fs::fchmod(&target, Mode::from_bits_truncate(0o600)).map_err(|_| TreeError::Io)?;
                let mut input = File::from(fd); let mut output = File::from(target); let mut hash = Sha256::new(); let mut bytes = 0u64; let mut buf = [0u8; 65536];
                loop {
                    let n = input.read(&mut buf).map_err(|_| TreeError::Io)?;
                    if n == 0 { break; }
                    bytes = bytes.checked_add(n as u64).ok_or(TreeError::TooLarge)?;
                    if bytes > self.limits.file_bytes { return Err(TreeError::TooLarge); }
                    hash.update(&buf[..n]); output.write_all(&buf[..n]).map_err(|_| TreeError::Io)?;
                }
                self.out.push(Entry { path: path.to_owned(), bytes, sha256: format!("{:x}", hash.finalize()) }); Ok(())
            }
            _ => self.skipped(),
        }
    }
}
fn directory(parent: &OwnedFd, name: &OsStr) -> Result<OwnedFd, TreeError> {
    let created = match fs::mkdirat(parent, name, Mode::from_bits_truncate(0o700)) {
        Ok(()) => true, Err(rustix::io::Errno::EXIST) => false, Err(_) => return Err(TreeError::Io),
    };
    let fd = fs::openat(parent, name, DIR_FLAGS, Mode::empty()).map_err(|_| TreeError::Io)?;
    if created { fs::fchmod(&fd, Mode::from_bits_truncate(0o700)).map_err(|_| TreeError::Io)?; }
    Ok(fd)
}
pub(crate) fn copy(root: &Path, rel: &str, dest: &Path, skip: &dyn Fn(&str) -> bool, limits: &Limits, out: &mut Vec<Entry>, skipped: &mut u64) -> Result<(), TreeError> {
    let parts: Vec<_> = Path::new(rel).components().map(|c| match c { Component::Normal(n) => Ok(n), _ => Err(TreeError::Io) }).collect::<Result<_, _>>()?;
    if parts.is_empty() { return Err(TreeError::Io); }
    let mut source = fs::open(root, DIR_FLAGS, Mode::empty()).map_err(|_| TreeError::Io)?;
    let mut copier = Copier { skip, limits, out, skipped };
    let mut walked = String::new();
    let mut parents = Vec::new();
    for name in &parts[..parts.len()-1] {
        if !walked.is_empty() { walked.push('/'); } walked.push_str(name.to_str().ok_or(TreeError::Io)?);
        if (copier.skip)(&walked) { return copier.skipped(); }
        let Some(fd) = copier.open(&source, name, true)? else { return Ok(()); };
        if FileType::from_raw_mode(fs::fstat(&fd).map_err(|_| TreeError::Io)?.st_mode) != FileType::Directory { return copier.skipped(); }
        source = fd; parents.push(*name);
    }
    let mut target = fs::open(dest, DIR_FLAGS, Mode::empty()).map_err(|_| TreeError::Io)?;
    for name in parents { target = directory(&target, name)?; }
    copier.visit(&source, parts[parts.len()-1], &target, rel, 0, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::{symlink, PermissionsExt}, sync::mpsc, time::Duration};
    fn fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let t = tempfile::tempdir().unwrap(); let root = t.path().join("root"); let dest = t.path().join("dest");
        fs::create_dir(&root).unwrap(); fs::create_dir(&dest).unwrap(); (t, root, dest)
    }
    #[test]
    fn nested_hashes_modes_and_order() {
        let (_t, root, dest) = fixture(); fs::create_dir_all(root.join("a/sub")).unwrap();
        fs::write(root.join("a/z"), b"abc").unwrap(); fs::write(root.join("a/sub/b"), b"").unwrap();
        let mut out = vec![]; let mut skipped = 0;
        copy(&root, "a", &dest, &|_| false, &Limits::default(), &mut out, &mut skipped).unwrap();
        assert_eq!(out.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(), ["a/sub/b", "a/z"]);
        assert_eq!(out[1].bytes, 3); assert_eq!(out[1].sha256, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(fs::read(dest.join("a/z")).unwrap(), b"abc");
        for p in ["a", "a/sub"] { assert_eq!(fs::metadata(dest.join(p)).unwrap().permissions().mode() & 0o777, 0o700); }
        assert_eq!(fs::metadata(dest.join("a/z")).unwrap().permissions().mode() & 0o777, 0o600); assert_eq!(skipped, 0);
    }
    #[test]
    fn missing_and_skip() {
        let (_t, root, dest) = fixture(); fs::create_dir(root.join("a")).unwrap(); fs::write(root.join("a/x"), b"x").unwrap();
        let mut out = vec![]; let mut skipped = 0;
        copy(&root, "missing/x", &dest, &|_| false, &Limits::default(), &mut out, &mut skipped).unwrap();
        copy(&root, "a", &dest, &|p| p == "a/x", &Limits::default(), &mut out, &mut skipped).unwrap();
        assert!(out.is_empty()); assert_eq!(skipped, 1); assert!(!dest.join("a/x").exists());
    }
    #[test]
    fn links_and_fifo_are_skipped() {
        let (t, root, dest) = fixture(); fs::write(t.path().join("outside"), b"secret").unwrap();
        fs::create_dir(root.join("a")).unwrap(); symlink(t.path().join("outside"), root.join("a/filelink")).unwrap();
        symlink(t.path(), root.join("a/dirlink")).unwrap();
        rustix::fs::mknodat(rustix::fs::CWD, root.join("a/fifo"), rustix::fs::FileType::Fifo, rustix::fs::Mode::from_bits_truncate(0o600), rustix::fs::makedev(0,0)).unwrap();
        let (tx, rx) = mpsc::channel(); let r = root.clone(); let d = dest.clone();
        let h = std::thread::spawn(move || { let mut out=vec![]; let mut skipped=0; let result=copy(&r,"a",&d,&|_|false,&Limits::default(),&mut out,&mut skipped); tx.send((result, out.len(), skipped)).unwrap(); });
        let (result, count, skipped) = rx.recv_timeout(Duration::from_secs(5)).unwrap(); result.unwrap(); assert_eq!((count,skipped),(0,3)); h.join().unwrap();
        let mut out=vec![]; let mut skipped=0; copy(&root,"a/dirlink/outside",&dest,&|_|false,&Limits::default(),&mut out,&mut skipped).unwrap(); assert_eq!(skipped,1); assert!(out.is_empty());
    }
    #[test]
    fn limits_across_calls() {
        let (_t, root, dest) = fixture(); fs::create_dir_all(root.join("a/b")).unwrap(); fs::write(root.join("a/b/x"), b"1234").unwrap(); fs::write(root.join("y"), b"x").unwrap();
        let mut out=vec![]; let mut skipped=0; let mut limits=Limits::default(); limits.depth=1;
        assert!(matches!(copy(&root,"a",&dest,&|_|false,&limits,&mut out,&mut skipped),Err(TreeError::TooLarge)));
        let dest2 = _t.path().join("dest2"); fs::create_dir(&dest2).unwrap(); limits.depth=64; limits.file_bytes=3;
        assert!(matches!(copy(&root,"a/b/x",&dest2,&|_|false,&limits,&mut out,&mut skipped),Err(TreeError::TooLarge)));
        let dest3 = _t.path().join("dest3"); fs::create_dir(&dest3).unwrap(); limits.file_bytes=4; limits.entries=1;
        copy(&root,"y",&dest3,&|_|false,&limits,&mut out,&mut skipped).unwrap();
        assert!(matches!(copy(&root,"a/b/x",&dest3,&|_|false,&limits,&mut out,&mut skipped),Err(TreeError::TooMany)));
    }
}
