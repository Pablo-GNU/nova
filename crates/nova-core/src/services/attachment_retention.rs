use std::{fs, io, path::Path, time::{Duration, SystemTime}};

pub fn touch(path: &Path) -> io::Result<()> {
    fs::OpenOptions::new().write(true).open(path)?.set_times(fs::FileTimes::new().set_modified(SystemTime::now()))
}

#[cfg(unix)]
pub fn sweep(work_dir: &Path, now: SystemTime, max_age: Duration) -> io::Result<(u64, u64)> {
    use rustix::fs::{open, openat, unlinkat, AtFlags, Dir, Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let work = match open(work_dir, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok((0, 0)),
        Err(e) => return Err(e.into()),
    };
    let root = match openat(&work, "attachments", flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP) => return Ok((0, 0)),
        Err(e) => return Err(e.into()),
    };
    let mut removed = (0, 0);
    for item in Dir::read_from(&root)? {
        let item = item?;
        let name = item.file_name();
        if name.to_bytes() == b"." || name.to_bytes() == b".." { continue; }
        let dir = match openat(&root, name, flags, Mode::empty()) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP) => continue,
            Err(e) => return Err(e.into()),
        };
        for entry in Dir::read_from(&dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if name.to_bytes() == b"." || name.to_bytes() == b".." { continue; }
            let fd = match openat(&dir, name, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK, Mode::empty()) {
                Ok(fd) => fd,
                Err(rustix::io::Errno::NOENT | rustix::io::Errno::LOOP) => continue,
                Err(e) => return Err(e.into()),
            };
            let metadata = fs::File::from(fd).metadata()?;
            if metadata.is_file() && now.duration_since(metadata.modified()?).is_ok_and(|age| age > max_age) {
                match unlinkat(&dir, name, AtFlags::empty()) {
                    Ok(()) => { removed.0 += 1; removed.1 += metadata.len(); },
                    Err(rustix::io::Errno::NOENT) => (),
                    Err(e) => return Err(e.into()),
                }
            }
        }
        match unlinkat(&root, name, AtFlags::REMOVEDIR) {
            Ok(()) | Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTEMPTY | rustix::io::Errno::EXIST) => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(removed)
}

#[cfg(not(unix))]
pub fn sweep(work_dir: &Path, now: SystemTime, max_age: Duration) -> io::Result<(u64, u64)> {
    let root = work_dir.join("attachments");
    let metadata = match fs::symlink_metadata(&root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(error) => return Err(error),
    };
    if !metadata.file_type().is_dir() { return Ok((0, 0)); }
    let mut removed = (0, 0);
    for conversation in fs::read_dir(root)? {
        let conversation = conversation?;
        if !conversation.file_type()?.is_dir() { continue; }
        for entry in fs::read_dir(conversation.path())? {
            let entry = entry?;
            let metadata = fs::symlink_metadata(entry.path())?;
            if metadata.file_type().is_file() && now.duration_since(metadata.modified()?).is_ok_and(|age| age > max_age) {
                fs::remove_file(entry.path())?;
                removed.0 += 1;
                removed.1 += metadata.len();
            }
        }
        match fs::remove_dir(conversation.path()) {
            Ok(()) => (),
            Err(error) if matches!(error.kind(), io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound) => (),
            Err(error) => return Err(error),
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::{Duration, SystemTime}};

    #[test]
    fn sweep_retains_recent_and_does_not_follow_links() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = root.join("attachments/chat");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(root.join("attachments/empty")).unwrap();
        fs::write(dir.join("old"), b"old").unwrap();
        fs::write(dir.join("recent"), b"recent").unwrap();
        fs::write(dir.join("boundary"), b"boundary").unwrap();
        fs::write(root.join("outside"), b"outside").unwrap();
        let now = SystemTime::now();
        let old = now - Duration::from_secs(31 * 86400);
        fs::File::open(dir.join("boundary")).unwrap().set_times(fs::FileTimes::new().set_modified(now - Duration::from_secs(30 * 86400))).unwrap();
        for path in [dir.join("old"), root.join("outside")] {
            fs::File::open(path).unwrap().set_times(fs::FileTimes::new().set_modified(old)).unwrap();
        }
        #[cfg(unix)] {
            std::os::unix::fs::symlink(root.join("outside"), dir.join("link")).unwrap();
            std::os::unix::fs::symlink(root, root.join("attachments/escape")).unwrap();
        }
        assert_eq!(sweep(root, now, Duration::from_secs(30 * 86400)).unwrap(), (1, 3));
        assert!(!dir.join("old").exists());
        assert!(dir.join("recent").exists());
        assert!(dir.join("boundary").exists());
        assert_eq!(fs::read(root.join("outside")).unwrap(), b"outside");
        assert!(!root.join("attachments/empty").exists());
        #[cfg(unix)] assert!(fs::symlink_metadata(dir.join("link")).unwrap().file_type().is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_attachment_root_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(outside.join("chat")).unwrap();
        fs::write(outside.join("chat/file"), b"data").unwrap();
        std::os::unix::fs::symlink(&outside, work.join("attachments")).unwrap();
        assert_eq!(sweep(&work, SystemTime::now() + Duration::from_secs(31 * 86400), Duration::from_secs(30 * 86400)).unwrap(), (0, 0));
        assert!(outside.join("chat/file").exists());
    }
}
