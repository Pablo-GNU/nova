use std::{fs, io, path::Path, time::{Duration, SystemTime}};

pub fn touch(path: &Path) -> io::Result<()> {
    let times = || fs::FileTimes::new().set_modified(SystemTime::now());
    fs::File::open(path).and_then(|file| file.set_times(times()))
        .or_else(|_| fs::OpenOptions::new().write(true).open(path)?.set_times(times()))
}

fn old_enough(metadata: &fs::Metadata, now: SystemTime, age: Duration) -> io::Result<bool> {
    Ok(now.duration_since(metadata.modified()?).is_ok_and(|elapsed| elapsed > age))
}

fn skipped<E: std::fmt::Display>(counts: &mut (u64, u64), error: E) {
    counts.1 += 1;
    eprintln!("attachment retention: skipped entry: {error}");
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
    let mut counts = (0, 0);
    for item in Dir::read_from(&root)? {
        let item = match item { Ok(item) => item, Err(e) => { skipped(&mut counts, e); continue; } };
        let name = item.file_name();
        if name.to_bytes() == b"." || name.to_bytes() == b".." { continue; }
        let dir = match openat(&root, name, flags, Mode::empty()) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP) => continue,
            Err(e) => { skipped(&mut counts, e); continue; }
        };
        let entries = match Dir::read_from(&dir) {
            Ok(entries) => entries,
            Err(e) => { skipped(&mut counts, e); continue; }
        };
        for entry in entries {
            let entry = match entry { Ok(entry) => entry, Err(e) => { skipped(&mut counts, e); continue; } };
            let name = entry.file_name();
            if name.to_bytes() == b"." || name.to_bytes() == b".." { continue; }
            let fd = match openat(&dir, name, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK, Mode::empty()) {
                Ok(fd) => fd,
                Err(rustix::io::Errno::NOENT | rustix::io::Errno::LOOP) => continue,
                Err(e) => { skipped(&mut counts, e); continue; }
            };
            let metadata = match fs::File::from(fd).metadata() {
                Ok(metadata) => metadata,
                Err(e) => { skipped(&mut counts, e); continue; }
            };
            if !metadata.is_file() { continue; }
            let old = match old_enough(&metadata, now, max_age) {
                Ok(old) => old,
                Err(e) => { skipped(&mut counts, e); continue; }
            };
            if old {
                match unlinkat(&dir, name, AtFlags::empty()) {
                    Ok(()) => counts.0 += 1,
                    Err(rustix::io::Errno::NOENT) => (),
                    Err(e) => skipped(&mut counts, e),
                }
            }
        }
        let metadata = match fs::File::from(dir).metadata() {
            Ok(metadata) => metadata,
            Err(e) => { skipped(&mut counts, e); continue; }
        };
        match old_enough(&metadata, now, Duration::from_secs(3600)) {
            Ok(false) => continue,
            Err(e) => { skipped(&mut counts, e); continue; }
            Ok(true) => (),
        }
        match unlinkat(&root, name, AtFlags::REMOVEDIR) {
            Ok(()) | Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTEMPTY | rustix::io::Errno::EXIST) => (),
            Err(e) => skipped(&mut counts, e),
        }
    }
    Ok(counts)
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
    let mut counts = (0, 0);
    for conversation in fs::read_dir(root)? {
        let conversation = match conversation { Ok(entry) => entry, Err(e) => { skipped(&mut counts, e); continue; } };
        let metadata = match fs::symlink_metadata(conversation.path()) {
            Ok(metadata) => metadata,
            Err(e) => { skipped(&mut counts, e); continue; }
        };
        if !metadata.file_type().is_dir() { continue; }
        let entries = match fs::read_dir(conversation.path()) {
            Ok(entries) => entries,
            Err(e) => { skipped(&mut counts, e); continue; }
        };
        for entry in entries {
            let entry = match entry { Ok(entry) => entry, Err(e) => { skipped(&mut counts, e); continue; } };
            let metadata = match fs::symlink_metadata(entry.path()) {
                Ok(metadata) => metadata,
                Err(e) => { skipped(&mut counts, e); continue; }
            };
            if !metadata.file_type().is_file() { continue; }
            let old = match old_enough(&metadata, now, max_age) {
                Ok(old) => old,
                Err(e) => { skipped(&mut counts, e); continue; }
            };
            if old {
                match fs::remove_file(entry.path()) {
                    Ok(()) => counts.0 += 1,
                    Err(e) => skipped(&mut counts, e),
                }
            }
        }
        let metadata = match fs::symlink_metadata(conversation.path()) {
            Ok(metadata) => metadata,
            Err(e) => { skipped(&mut counts, e); continue; }
        };
        if !metadata.file_type().is_dir() { continue; }
        match old_enough(&metadata, now, Duration::from_secs(3600)) {
            Ok(false) => continue,
            Err(e) => { skipped(&mut counts, e); continue; }
            Ok(true) => (),
        }
        match fs::remove_dir(conversation.path()) {
            Ok(()) => (),
            Err(error) if matches!(error.kind(), io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound) => (),
            Err(error) => skipped(&mut counts, error),
        }
    }
    Ok(counts)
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
        fs::File::open(root.join("attachments/empty")).unwrap().set_times(fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(7200))).unwrap();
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
        assert_eq!(sweep(root, now, Duration::from_secs(30 * 86400)).unwrap(), (1, 0));
        assert!(!dir.join("old").exists());
        assert!(dir.join("recent").exists());
        assert!(dir.join("boundary").exists());
        assert_eq!(fs::read(root.join("outside")).unwrap(), b"outside");
        assert!(!root.join("attachments/empty").exists());
        #[cfg(unix)] assert!(fs::symlink_metadata(dir.join("link")).unwrap().file_type().is_symlink());
    }

    #[test]
    fn sweep_keeps_recent_empty_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let recent = tmp.path().join("attachments/recent");
        let old = tmp.path().join("attachments/old");
        fs::create_dir_all(&recent).unwrap();
        fs::create_dir_all(&old).unwrap();
        let now = SystemTime::now();
        fs::File::open(&old).unwrap().set_times(fs::FileTimes::new().set_modified(now - Duration::from_secs(3601))).unwrap();
        sweep(tmp.path(), now, Duration::from_secs(30 * 86400)).unwrap();
        assert!(recent.exists());
        assert!(!old.exists());
    }

    #[cfg(unix)]
    #[test]
    fn sweep_skips_undeletable_entry_and_continues() {
        use std::os::unix::fs::PermissionsExt;
        if rustix::process::geteuid().is_root() { eprintln!("skipping permission test as root"); return; }
        let tmp = tempfile::tempdir().unwrap();
        let locked = tmp.path().join("attachments/locked");
        let other = tmp.path().join("attachments/other");
        fs::create_dir_all(&locked).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::write(locked.join("file"), b"locked").unwrap();
        fs::write(other.join("file"), b"other").unwrap();
        let now = SystemTime::now();
        for path in [locked.join("file"), other.join("file")] {
            fs::File::open(path).unwrap().set_times(fs::FileTimes::new().set_modified(now - Duration::from_secs(100))).unwrap();
        }
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let result = sweep(tmp.path(), now, Duration::from_secs(10));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(result.unwrap(), (1, 1));
        assert!(locked.join("file").exists());
        assert!(!other.join("file").exists());
    }

    #[cfg(unix)]
    #[test]
    fn touch_readonly_owned_file() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file");
        fs::write(&file, b"data").unwrap();
        let old = SystemTime::now() - Duration::from_secs(60);
        fs::File::open(&file).unwrap().set_times(fs::FileTimes::new().set_modified(old)).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
        touch(&file).unwrap();
        assert!(fs::metadata(&file).unwrap().modified().unwrap() > old);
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
