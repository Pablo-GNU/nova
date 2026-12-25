//! Descriptor-relative access to files controlled by the brain.
use std::{ffi::{OsStr, OsString}, io, path::{Component, Path}};

fn components(path: &Path, allow_empty: bool) -> io::Result<Vec<&OsStr>> {
    let mut result = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => result.push(name),
            _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid brain path")),
        }
    }
    if result.is_empty() && !allow_empty {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty brain path"));
    }
    Ok(result)
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::{fs::File, io::{Read, Write}, os::{fd::OwnedFd, unix::{ffi::OsStrExt, fs::MetadataExt}}};
    use rustix::fs::{self, AtFlags, Dir, Mode, OFlags};

    const DIR_FLAGS: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC);

    pub(crate) struct BrainRoot { root: OwnedFd }

    impl BrainRoot {
        pub fn open(root: &Path) -> io::Result<Self> {
            Ok(Self { root: fs::open(root, DIR_FLAGS, Mode::empty())? })
        }

        fn walk(&self, dirs: &[&OsStr], create: bool) -> io::Result<OwnedFd> {
            let mut fd = rustix::io::fcntl_dupfd_cloexec(&self.root, 0)?;
            for name in dirs {
                if create {
                    match fs::mkdirat(&fd, *name, Mode::from_bits_truncate(0o700)) {
                        Ok(()) | Err(rustix::io::Errno::EXIST) => (),
                        Err(error) => return Err(error.into()),
                    }
                }
                fd = fs::openat(&fd, *name, DIR_FLAGS, Mode::empty())?;
            }
            Ok(fd)
        }

        pub fn open_file(&self, rel: &Path) -> io::Result<File> {
            let parts = components(rel, false)?;
            let (name, dirs) = parts.split_last().expect("nonempty");
            let parent = self.walk(dirs, false)?;
            let fd = fs::openat(&parent, *name, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())?;
            let file = File::from(fd);
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.nlink() != 1 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid brain file"));
            }
            Ok(file)
        }

        pub fn read_link(&self, rel: &Path) -> io::Result<std::path::PathBuf> {
            use std::os::unix::ffi::OsStringExt;
            let parts = components(rel, false)?;
            let (name, dirs) = parts.split_last().expect("nonempty");
            let parent = self.walk(dirs, false)?;
            let target = fs::readlinkat(&parent, *name, Vec::new())?;
            Ok(OsString::from_vec(target.into_bytes()).into())
        }

        pub fn read(&self, rel: &Path, max: u64) -> io::Result<Vec<u8>> {
            let file = self.open_file(rel)?;
            if file.metadata()?.len() > max { return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid brain file")); }
            let mut data = Vec::new();
            file.take(max.saturating_add(1)).read_to_end(&mut data)?;
            if data.len() as u64 > max {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "brain file too large"));
            }
            Ok(data)
        }

        pub fn write_atomic(&self, rel: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
            let parts = components(rel, false)?;
            let (name, dirs) = parts.split_last().expect("nonempty");
            let parent = self.walk(dirs, true)?;
            let mut random = [0u8; 16];
            getrandom::fill(&mut random).map_err(io::Error::other)?;
            let mut temp = format!(".nova-{}-", std::process::id());
            for byte in random { use std::fmt::Write as _; write!(&mut temp, "{byte:02x}").expect("string write"); }
            let fd = fs::openat(&parent, temp.as_str(), OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::from_bits_truncate(0o600))?;
            let result = (|| {
                fs::fchmod(&fd, Mode::from_bits_truncate(mode))?;
                let mut file = File::from(fd);
                file.write_all(bytes)?;
                file.sync_all()?;
                fs::renameat(&parent, temp.as_str(), &parent, *name)?;
                rustix::fs::fsync(&parent)?;
                Ok(())
            })();
            if result.is_err() { let _ = fs::unlinkat(&parent, temp.as_str(), AtFlags::empty()); }
            result
        }

        pub fn remove_file(&self, rel: &Path) -> io::Result<()> {
            let parts = components(rel, false)?;
            let (name, dirs) = parts.split_last().expect("nonempty");
            let parent = self.walk(dirs, false)?;
            Ok(fs::unlinkat(&parent, *name, AtFlags::empty())?)
        }

        pub fn is_regular(&self, rel: &Path) -> io::Result<bool> {
            let parts = components(rel, false)?;
            let (name, dirs) = parts.split_last().expect("nonempty");
            let parent = match self.walk(dirs, false) {
                Ok(fd) => fd,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(error) => return Err(error),
            };
            match fs::statat(&parent, *name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => Ok(fs::FileType::from_raw_mode(stat.st_mode) == fs::FileType::RegularFile && stat.st_nlink == 1),
                Err(rustix::io::Errno::NOENT) => Ok(false),
                Err(error) => Err(error.into()),
            }
        }

        pub fn metadata(&self) -> io::Result<std::fs::Metadata> {
            File::from(rustix::io::fcntl_dupfd_cloexec(&self.root, 0)?).metadata()
        }

        pub fn list(&self, rel: &Path) -> io::Result<Vec<OsString>> {
            self.list_bounded(rel, usize::MAX)
        }

        pub fn list_bounded(&self, rel: &Path, max: usize) -> io::Result<Vec<OsString>> {
            let fd = self.walk(&components(rel, true)?, false)?;
            let mut names = Vec::new();
            for entry in Dir::read_from(&fd)? {
                let entry = entry?;
                let bytes = entry.file_name().to_bytes();
                if bytes != b"." && bytes != b".." {
                    if names.len() == max { return Err(io::Error::new(io::ErrorKind::InvalidData, "too many entries")); }
                    names.push(OsStr::from_bytes(bytes).to_os_string());
                }
            }
            Ok(names)
        }

        pub fn private_dir(&self, rel: &Path) -> io::Result<Self> {
            self.private_dir_checked(rel, |_| Ok(()))
        }

        pub fn private_dir_checked(&self, rel: &Path, check: impl FnOnce(&std::fs::Metadata) -> io::Result<()>) -> io::Result<Self> {
            let root = self.walk(&components(rel, false)?, true)?;
            let result = Self { root };
            check(&result.metadata()?)?;
            fs::fchmod(&result.root, Mode::from_bits_truncate(0o700))?;
            Ok(result)
        }

        pub fn link_from(&self, source: &Path, name: &OsStr) -> io::Result<()> {
            if !source.is_absolute() || components(Path::new(name), false)?.as_slice() != [name] {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid link path"));
            }
            Ok(fs::linkat(fs::CWD, source, &self.root, name, AtFlags::empty())?)
        }

        pub fn is_link_to(&self, source: &Path, name: &OsStr) -> io::Result<bool> {
            if !source.is_absolute() || components(Path::new(name), false)?.as_slice() != [name] {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid link path"));
            }
            let dest = fs::statat(&self.root, name, AtFlags::SYMLINK_NOFOLLOW)?;
            let original = fs::statat(fs::CWD, source, AtFlags::SYMLINK_NOFOLLOW)?;
            Ok(fs::FileType::from_raw_mode(dest.st_mode) == fs::FileType::RegularFile && fs::FileType::from_raw_mode(original.st_mode) == fs::FileType::RegularFile && dest.st_dev == original.st_dev && dest.st_ino == original.st_ino)
        }

        #[allow(dead_code)] // used by session access
        pub fn create_dir_all(&self, rel: &Path) -> io::Result<()> {
            self.walk(&components(rel, true)?, true)?;
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn read_link_refuses_unsafe_paths_and_regular_files() {
            use std::{fs, os::unix::fs::symlink};
            let temp = tempfile::tempdir().unwrap();
            fs::create_dir(temp.path().join("dir")).unwrap();
            fs::write(temp.path().join("dir/file"), "data").unwrap();
            symlink("relative/target", temp.path().join("dir/link")).unwrap();
            symlink("dir", temp.path().join("parent_link")).unwrap();
            let root = BrainRoot::open(temp.path()).unwrap();
            assert_eq!(root.read_link(Path::new("dir/link")).unwrap(), Path::new("relative/target"));
            assert!(root.read_link(Path::new("dir/file")).is_err());
            assert!(root.read_link(Path::new("parent_link/link")).is_err());
            assert_eq!(root.read_link(Path::new("dir/../dir/link")).unwrap_err().kind(),
                io::ErrorKind::InvalidInput);
        }

        #[test]
        fn walked_root_is_close_on_exec() {
            let temp = tempfile::tempdir().unwrap();
            let root = BrainRoot::open(temp.path()).unwrap();
            let fd = root.walk(&[], false).unwrap();
            assert!(rustix::io::fcntl_getfd(&fd).unwrap().contains(rustix::io::FdFlags::CLOEXEC));
        }
    }
}

#[cfg(not(unix))]
mod platform {
    use super::*;
    use std::{fs, io::{Read, Write}, path::PathBuf};

    pub(crate) struct BrainRoot { root: PathBuf }
    impl BrainRoot {
        pub fn open(root: &Path) -> io::Result<Self> {
            if !fs::metadata(root)?.is_dir() { return Err(io::Error::new(io::ErrorKind::NotADirectory, "brain root is not a directory")); }
            Ok(Self { root: root.to_path_buf() })
        }
        fn path(&self, rel: &Path, allow_empty: bool) -> io::Result<PathBuf> {
            components(rel, allow_empty)?;
            Ok(self.root.join(rel))
        }
        pub fn open_file(&self, rel: &Path) -> io::Result<fs::File> {
            let file = fs::File::open(self.path(rel, false)?)?;
            if !file.metadata()?.is_file() { return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid brain file")); }
            Ok(file)
        }
        pub fn read_link(&self, rel: &Path) -> io::Result<PathBuf> {
            let parts = components(rel, false)?;
            let (name, dirs) = parts.split_last().expect("nonempty");
            let mut parent = self.root.clone();
            for dir in dirs {
                parent.push(dir);
                if fs::symlink_metadata(&parent)?.file_type().is_symlink() {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "symlinked parent"));
                }
            }
            fs::read_link(parent.join(name))
        }
        pub fn read(&self, rel: &Path, max: u64) -> io::Result<Vec<u8>> {
            let file = self.open_file(rel)?;
            if file.metadata()?.len() > max { return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid brain file")); }
            let mut data = Vec::new(); file.take(max.saturating_add(1)).read_to_end(&mut data)?;
            if data.len() as u64 > max { return Err(io::Error::new(io::ErrorKind::InvalidData, "brain file too large")); }
            Ok(data)
        }
        pub fn write_atomic(&self, rel: &Path, bytes: &[u8], _mode: u32) -> io::Result<()> {
            let path = self.path(rel, false)?;
            let parent = path.parent().expect("file parent"); fs::create_dir_all(parent)?;
            let mut random = [0u8; 16]; getrandom::fill(&mut random).map_err(io::Error::other)?;
            let mut name = format!(".nova-{}-", std::process::id());
            for byte in random { use std::fmt::Write as _; write!(&mut name, "{byte:02x}").expect("string write"); }
            let temp = parent.join(name);
            let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
            let result = (|| { file.write_all(bytes)?; file.sync_all()?; drop(file); fs::rename(&temp, path) })();
            if result.is_err() { let _ = fs::remove_file(temp); }
            result
        }
        pub fn remove_file(&self, rel: &Path) -> io::Result<()> { fs::remove_file(self.path(rel, false)?) }
        pub fn is_regular(&self, rel: &Path) -> io::Result<bool> {
            match fs::symlink_metadata(self.path(rel, false)?) {
                Ok(metadata) => Ok(metadata.is_file()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error),
            }
        }
        pub fn metadata(&self) -> io::Result<fs::Metadata> { fs::metadata(&self.root) }
        pub fn list(&self, rel: &Path) -> io::Result<Vec<OsString>> { self.list_bounded(rel, usize::MAX) }
        pub fn list_bounded(&self, rel: &Path, max: usize) -> io::Result<Vec<OsString>> {
            let mut names = Vec::new();
            for entry in fs::read_dir(self.path(rel, true)?)? {
                let entry = entry?;
                if names.len() == max { return Err(io::Error::new(io::ErrorKind::InvalidData, "too many entries")); }
                names.push(entry.file_name());
            }
            Ok(names)
        }
        pub fn private_dir(&self, rel: &Path) -> io::Result<Self> { self.private_dir_checked(rel, |_| Ok(())) }
        pub fn private_dir_checked(&self, rel: &Path, check: impl FnOnce(&fs::Metadata) -> io::Result<()>) -> io::Result<Self> {
            let path = self.path(rel, false)?; fs::create_dir_all(&path)?;
            let result = Self::open(&path)?; check(&result.metadata()?)?; Ok(result)
        }
        pub fn link_from(&self, source: &Path, name: &OsStr) -> io::Result<()> {
            if !source.is_absolute() || components(Path::new(name), false)?.as_slice() != [name] { return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid link path")); }
            fs::hard_link(source, self.root.join(name))
        }
        pub fn is_link_to(&self, _source: &Path, _name: &OsStr) -> io::Result<bool> { Ok(false) }
        #[allow(dead_code)] // used by session access
        pub fn create_dir_all(&self, rel: &Path) -> io::Result<()> { fs::create_dir_all(self.path(rel, true)?) }
    }
}

pub(crate) use platform::BrainRoot;

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::{symlink, PermissionsExt}, sync::mpsc, time::Duration};

    fn fixture() -> (tempfile::TempDir, BrainRoot) {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("root")).unwrap();
        fs::create_dir(temp.path().join("outside")).unwrap();
        let root = BrainRoot::open(&temp.path().join("root")).unwrap();
        (temp, root)
    }
    fn p(path: &str) -> &Path { Path::new(path) }
    fn fifo(path: &Path) {
        rustix::fs::mknodat(rustix::fs::CWD, path, rustix::fs::FileType::Fifo, rustix::fs::Mode::from_bits_truncate(0o600), rustix::fs::makedev(0, 0)).unwrap();
    }

    #[test]
    fn open_private_dir_and_link_from_are_confined() {
        use std::io::Read;
        let (temp, root) = fixture();
        let source = temp.path().join("outside/source"); fs::write(&source, b"data").unwrap();
        let attachments = root.private_dir(p("attachments")).unwrap();
        let dir = attachments.private_dir(p("chat")).unwrap();
        for path in ["root/attachments", "root/attachments/chat"] { assert_eq!(fs::metadata(temp.path().join(path)).unwrap().permissions().mode() & 0o777, 0o700); }
        dir.link_from(&source, OsStr::new("item")).unwrap();
        assert_eq!(dir.link_from(&source, OsStr::new("item")).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(dir.link_from(&source, OsStr::new("a/../item")).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert!(dir.open_file(p("item")).is_err());
        fs::remove_file(&source).unwrap();
        let mut file = dir.open_file(p("item")).unwrap(); let mut bytes=Vec::new(); file.read_to_end(&mut bytes).unwrap(); assert_eq!(bytes,b"data");
    }

    #[test]
    fn write_read_modes_and_cleanup() {
        let (temp, root) = fixture();
        root.write_atomic(p("a/b/file"), b"content", 0o640).unwrap();
        assert_eq!(root.read(p("a/b/file"), 7).unwrap(), b"content");
        for dir in ["a", "a/b"] { assert_eq!(fs::metadata(temp.path().join("root").join(dir)).unwrap().permissions().mode() & 0o777, 0o700); }
        assert_eq!(fs::metadata(temp.path().join("root/a/b/file")).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(root.list(p("a/b")).unwrap(), vec![OsString::from("file")]);
        root.create_dir_all(p("a/b/c")).unwrap();
        root.create_dir_all(p("")).unwrap();
    }

    #[test]
    fn symlink_and_dangling_reads_fail() {
        let (temp, root) = fixture();
        fs::write(temp.path().join("outside/file"), b"outside").unwrap();
        symlink(temp.path().join("outside/file"), temp.path().join("root/link")).unwrap();
        symlink(temp.path().join("outside/missing"), temp.path().join("root/dangling")).unwrap();
        assert!(root.read(p("link"), 100).is_err());
        assert!(root.read(p("dangling"), 100).is_err());
        assert_eq!(fs::read(temp.path().join("outside/file")).unwrap(), b"outside");
    }

    #[test]
    fn symlinked_middle_is_refused() {
        let (temp, root) = fixture();
        symlink(temp.path().join("outside"), temp.path().join("root/link")).unwrap();
        assert!(root.read(p("link/file"), 100).is_err());
        assert!(root.write_atomic(p("link/file"), b"bad", 0o600).is_err());
        assert!(root.create_dir_all(p("link/dir")).is_err());
        assert_eq!(fs::read_dir(temp.path().join("outside")).unwrap().count(), 0);
    }

    #[test]
    fn write_replaces_final_symlink() {
        let (temp, root) = fixture();
        let outside = temp.path().join("outside/file"); fs::write(&outside, b"outside").unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&outside, temp.path().join("root/link")).unwrap();
        root.write_atomic(p("link"), b"new", 0o600).unwrap();
        assert_eq!(root.read(p("link"), 10).unwrap(), b"new");
        assert!(!fs::symlink_metadata(temp.path().join("root/link")).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(&outside).unwrap(), b"outside");
        assert_eq!(fs::metadata(outside).unwrap().permissions().mode() & 0o777, 0o644);
    }

    #[test]
    fn fifo_read_is_nonblocking() {
        let (temp, root) = fixture(); fifo(&temp.path().join("root/pipe"));
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || { tx.send(root.read(p("pipe"), 10).is_err()).unwrap(); });
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap());
        handle.join().unwrap();
    }

    #[test]
    fn hard_link_is_refused() {
        let (temp, root) = fixture();
        fs::write(temp.path().join("outside/file"), b"outside").unwrap();
        fs::hard_link(temp.path().join("outside/file"), temp.path().join("root/file")).unwrap();
        assert_eq!(root.read(p("file"), 100).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(!root.is_regular(p("file")).unwrap());
    }

    #[test]
    fn read_size_limit() {
        let (_temp, root) = fixture(); root.write_atomic(p("file"), b"1234", 0o600).unwrap();
        assert_eq!(root.read(p("file"), 4).unwrap(), b"1234");
        assert_eq!(root.read(p("file"), 3).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn invalid_paths_are_rejected() {
        let (_temp, root) = fixture();
        for path in ["", "..", "a/../b", "/absolute", "."] {
            assert_eq!(root.read(p(path), 10).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{path:?}");
            assert_eq!(root.write_atomic(p(path), b"x", 0o600).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{path:?}");
            assert_eq!(root.remove_file(p(path)).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{path:?}");
        }
        assert_eq!(root.list(p("../outside")).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(root.create_dir_all(p("/absolute")).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn directory_at_file_name_is_refused_and_temp_removed() {
        let (temp, root) = fixture(); fs::create_dir(temp.path().join("root/dir")).unwrap();
        assert!(root.read(p("dir"), 10).is_err());
        assert!(root.write_atomic(p("dir"), b"x", 0o600).is_err());
        assert_eq!(root.list(p("")).unwrap(), vec![OsString::from("dir")]);
    }

    #[test]
    fn symlink_root_and_missing_root_are_refused() {
        let (temp, _root) = fixture();
        symlink(temp.path().join("root"), temp.path().join("link")).unwrap();
        assert!(BrainRoot::open(&temp.path().join("link")).is_err());
        assert_eq!(BrainRoot::open(&temp.path().join("missing")).err().unwrap().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn unlink_and_file_type_do_not_follow_links() {
        let (temp, root) = fixture();
        let outside = temp.path().join("outside/file"); fs::write(&outside, b"outside").unwrap();
        symlink(&outside, temp.path().join("root/link")).unwrap();
        fifo(&temp.path().join("root/pipe")); fs::create_dir(temp.path().join("root/dir")).unwrap();
        for path in ["link", "pipe", "dir", "missing", "missing/file"] { assert!(!root.is_regular(p(path)).unwrap()); }
        root.write_atomic(p("file"), b"x", 0o600).unwrap(); assert!(root.is_regular(p("file")).unwrap());
        root.remove_file(p("link")).unwrap();
        assert!(fs::symlink_metadata(temp.path().join("root/link")).is_err());
        assert_eq!(fs::read(outside).unwrap(), b"outside");
    }

    #[test]
    fn list_names_and_refuse_symlinked_directory() {
        let (temp, root) = fixture(); fs::create_dir(temp.path().join("root/dir")).unwrap();
        fs::write(temp.path().join("root/dir/a"), b"").unwrap(); fs::write(temp.path().join("root/dir/b"), b"").unwrap();
        symlink(temp.path().join("outside"), temp.path().join("root/link")).unwrap();
        let mut names = root.list(p("dir")).unwrap(); names.sort();
        assert_eq!(names, vec![OsString::from("a"), OsString::from("b")]);
        assert!(root.list(p("link")).is_err());
    }
}
