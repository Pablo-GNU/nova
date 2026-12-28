use std::{fs, io::{self, Read, Write}, path::{Path, PathBuf}, process::{Command, Stdio},
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant}};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssueError {
    NotFound, NotPermitted, TimedOut, Failed(Option<i32>), BadOutput, LocalStorage,
}

pub trait Issuer: Send + Sync {
    fn issue(&self, name: &str) -> Result<Vec<u8>, IssueError>;
    fn issue_cancellable(&self, name: &str, _: &AtomicBool) -> Result<Vec<u8>, IssueError> {
        self.issue(name)
    }
}

pub struct Tailscale {
    program: PathBuf,
    temporary_root: PathBuf,
    timeout: Duration,
    #[cfg(test)]
    script: Option<PathBuf>,
}

impl Tailscale {
    pub fn new(program: PathBuf, temporary_root: PathBuf) -> Result<Self, IssueError> {
        if program != Path::new("/usr/bin/tailscale")
            && program != Path::new("/usr/local/bin/tailscale") {
            return Err(IssueError::NotPermitted);
        }
        if !fs::metadata(&program).map_err(|_| IssueError::NotFound)?.is_file() {
            return Err(IssueError::NotFound);
        }
        Ok(Self { program, temporary_root, timeout: Duration::from_secs(60),
            #[cfg(test)] script: None })
    }

    #[cfg(test)]
    fn for_tests(program: PathBuf, temporary_root: PathBuf, timeout: Duration) -> Self {
        Self { program: PathBuf::from("/bin/sh"), temporary_root, timeout,
            script: Some(program) }
    }
}

/// Remove only private, owned issuer scratch directories without following symlinks.
#[cfg(unix)]
pub(crate) fn cleanup_stale(root: &Path) -> io::Result<()> {
    use rustix::fs::{open, openat, unlinkat, AtFlags, Dir, Mode, OFlags};
    use std::os::unix::fs::MetadataExt;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let root = fs::File::from(open(root, flags, Mode::empty())?);
    let metadata = root.metadata()?;
    if metadata.uid() != rustix::process::geteuid().as_raw() || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "unsafe issuer root"));
    }
    fn clear(dir: &fs::File) -> io::Result<()> {
        use rustix::fs::{openat, unlinkat, AtFlags, Dir, Mode, OFlags};
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        for entry in Dir::read_from(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") { continue; }
            match openat(dir, name, flags, Mode::empty()) {
                Ok(child) => {
                    clear(&fs::File::from(child))?;
                    unlinkat(dir, name, AtFlags::REMOVEDIR)?;
                }
                Err(rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP) => {
                    unlinkat(dir, name, AtFlags::empty())?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
    for entry in Dir::read_from(&root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(suffix) = name.to_bytes().strip_prefix(b"pwa-issue-") else { continue };
        if suffix.len() != 32 || !suffix.iter().all(|c| c.is_ascii_digit()
            || (b'a'..=b'f').contains(c)) { continue; }
        let dir = match openat(&root, name, flags, Mode::empty()) {
            Ok(dir) => fs::File::from(dir),
            Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR
                | rustix::io::Errno::LOOP) => continue,
            Err(error) => return Err(error.into()),
        };
        if dir.metadata()?.uid() != rustix::process::geteuid().as_raw() { continue; }
        match openat(&dir, "key", OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK
            | OFlags::CLOEXEC, Mode::empty()) {
            Ok(key) => {
                let mut key = fs::File::from(key);
                let metadata = key.metadata()?;
                if metadata.is_file() {
                    if metadata.nlink() != 1 { continue; }
                    let zeros = [0u8; 4096];
                    let mut remaining = metadata.len();
                    while remaining > 0 {
                        let count = remaining.min(zeros.len() as u64) as usize;
                        key.write_all(&zeros[..count])?;
                        remaining -= count as u64;
                    }
                    key.sync_all()?;
                }
            }
            Err(rustix::io::Errno::NOENT | rustix::io::Errno::LOOP) => (),
            Err(error) => return Err(error.into()),
        }
        clear(&dir)?;
        unlinkat(&root, name, AtFlags::REMOVEDIR)?;
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn cleanup_stale(_: &Path) -> io::Result<()> { Ok(()) }

/// Resolve the executable anew for each issuance attempt.
pub(crate) struct AutoTailscale {
    root: PathBuf,
    #[cfg(test)]
    program: Option<PathBuf>,
}

impl AutoTailscale {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self { root, #[cfg(test)] program: None }
    }

    #[cfg(test)]
    fn for_tests(root: PathBuf, program: PathBuf) -> Self {
        Self { root, program: Some(program) }
    }
}

impl Issuer for AutoTailscale {
    fn issue(&self, name: &str) -> Result<Vec<u8>, IssueError> {
        self.issue_cancellable(name, &AtomicBool::new(false))
    }

    fn issue_cancellable(&self, name: &str, cancel: &AtomicBool) -> Result<Vec<u8>, IssueError> {
        #[cfg(test)]
        if let Some(program) = &self.program {
            if !program.is_file() { return Err(IssueError::NotFound); }
            return Tailscale::for_tests(program.clone(), self.root.clone(), Duration::from_secs(10))
                .issue_cancellable(name, cancel);
        }
        let issuer = ["/usr/bin/tailscale", "/usr/local/bin/tailscale"].iter()
            .find_map(|path| Tailscale::new(PathBuf::from(path), self.root.clone()).ok())
            .ok_or(IssueError::NotFound)?;
        issuer.issue_cancellable(name, cancel)
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn create(root: &Path) -> Result<Self, IssueError> {
        for _ in 0..8 {
            let mut random = [0u8; 16];
            getrandom::fill(&mut random).map_err(|_| IssueError::BadOutput)?;
            let name: String = random.iter().map(|b| format!("{b:02x}")).collect();
            let path = root.join(format!("pwa-issue-{name}"));
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err(IssueError::BadOutput),
            }
        }
        Err(IssueError::BadOutput)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let mut options = fs::OpenOptions::new();
        options.write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK)
                .bits() as i32);
        }
        if let Ok(mut key) = options.open(self.0.join("key")) {
            if let Ok(metadata) = key.metadata() {
                if metadata.is_file() {
                    let zeros = [0u8; 4096];
                    let mut remaining = metadata.len();
                    while remaining > 0 {
                        let count = remaining.min(zeros.len() as u64) as usize;
                        if key.write_all(&zeros[..count]).is_err() { break; }
                        remaining -= count as u64;
                    }
                    let _ = key.sync_all();
                }
            }
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn bounded_file(path: &Path) -> Result<Vec<u8>, IssueError> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK)
            .bits() as i32);
    }
    let file = options.open(path).map_err(|_| IssueError::BadOutput)?;
    if !file.metadata().map_err(|_| IssueError::BadOutput)?.is_file() {
        return Err(IssueError::BadOutput);
    }
    let mut data = Vec::new();
    file.take(65_537).read_to_end(&mut data).map_err(|_| IssueError::BadOutput)?;
    if data.is_empty() || data.len() > 65_536 { return Err(IssueError::BadOutput); }
    Ok(data)
}

fn drain(mut input: impl Read, output: Arc<Mutex<(Vec<u8>, bool)>>) {
    let mut buf = [0u8; 1024];
    while let Ok(count) = input.read(&mut buf) {
        if count == 0 { break; }
        let mut data = output.lock().unwrap();
        let space = 4096usize.saturating_sub(data.0.len());
        data.0.extend_from_slice(&buf[..count.min(space)]);
        if count > space { data.1 = true; }
    }
}

impl Issuer for Tailscale {
    fn issue(&self, name: &str) -> Result<Vec<u8>, IssueError> {
        self.issue_cancellable(name, &AtomicBool::new(false))
    }

    fn issue_cancellable(&self, name: &str, cancel: &AtomicBool) -> Result<Vec<u8>, IssueError> {
        if cancel.load(Ordering::Acquire) { return Err(IssueError::TimedOut); }
        let scratch = Scratch::create(&self.temporary_root)?;
        let mut cmd = Command::new(&self.program);
        #[cfg(test)]
        if let Some(script) = &self.script { cmd.arg(script); }
        cmd.args(["cert", "--cert-file"]).arg(scratch.0.join("crt"))
            .arg("--key-file").arg(scratch.0.join("key")).arg(name)
            .env_clear().stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for variable in ["PATH", "HOME"] {
            if let Some(value) = std::env::var_os(variable) { cmd.env(variable, value); }
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd.spawn().map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => IssueError::NotFound,
            io::ErrorKind::PermissionDenied => IssueError::NotPermitted,
            _ => IssueError::Failed(None),
        })?;
        let output = Arc::new(Mutex::new((Vec::new(), false)));
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let a = output.clone();
        let b = output.clone();
        let first = std::thread::spawn(move || drain(stdout, a));
        let second = std::thread::spawn(move || drain(stderr, b));
        let deadline = Instant::now() + self.timeout;
        let status = loop {
            if cancel.load(Ordering::Acquire) { break Err(IssueError::TimedOut); }
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(None) => break Err(IssueError::TimedOut),
                Err(_) => break Err(IssueError::Failed(None)),
            }
        };
        #[cfg(unix)]
        if let Some(group) = rustix::process::Pid::from_raw(child.id() as i32) {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        if status.is_err() { let _ = child.kill(); let _ = child.wait(); }
        let _ = first.join();
        let _ = second.join();
        let output = output.lock().unwrap();
        if output.1 { return Err(IssueError::BadOutput); }
        let status = status?;
        if !status.success() {
            let message = String::from_utf8_lossy(&output.0).to_ascii_lowercase();
            if message.contains("access denied") || message.contains("permission") {
                return Err(IssueError::NotPermitted);
            }
            return Err(IssueError::Failed(status.code()));
        }
        let mut cert = bounded_file(&scratch.0.join("crt"))?;
        let key = bounded_file(&scratch.0.join("key"))?;
        if !cert.ends_with(b"\n") { cert.push(b'\n'); }
        cert.extend_from_slice(&key);
        Ok(cert)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};

    fn setup(script: &str) -> (tempfile::TempDir, Tailscale) {
        let tmp = tempfile::tempdir().unwrap();
        let program = tmp.path().join("fake");
        fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let issuer = Tailscale::for_tests(program, tmp.path().to_path_buf(),
            Duration::from_secs(10));
        (tmp, issuer)
    }

    fn assert_clean(tmp: &tempfile::TempDir) {
        let mut names: Vec<_> = fs::read_dir(tmp.path()).unwrap()
            .map(|entry| entry.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["fake"]);
    }

    #[test]
    fn missing_program_is_discovered_again_on_next_attempt() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("fake");
        let issuer = AutoTailscale::for_tests(tmp.path().to_path_buf(), script.clone());
        assert_eq!(issuer.issue("nova.example.ts.net"), Err(IssueError::NotFound));
        fs::write(&script, "printf cert > \"$3\"; printf key > \"$5\"\n").unwrap();
        assert_eq!(issuer.issue("nova.example.ts.net").unwrap(), b"cert\nkey");
        assert_clean(&tmp);
    }

    #[test]
    fn stale_scratch_cleanup_ignores_other_entries_and_symlinks() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let stale = root.join(format!("pwa-issue-{}", "a".repeat(32)));
        fs::create_dir(&stale).unwrap();
        fs::write(stale.join("key"), b"private").unwrap();
        let wrong = root.join("pwa-issue-not-a-random-id");
        fs::create_dir(&wrong).unwrap();
        let regular = root.join(format!("pwa-issue-{}", "b".repeat(32)));
        fs::write(&regular, b"keep").unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("key"), b"keep").unwrap();
        let link = root.join(format!("pwa-issue-{}", "c".repeat(32)));
        symlink(&outside, &link).unwrap();
        let nested = root.join(format!("pwa-issue-{}", "d".repeat(32)));
        fs::create_dir(&nested).unwrap();
        symlink(outside.join("key"), nested.join("key")).unwrap();
        let root_link = tmp.path().join("root-link");
        symlink(&root, &root_link).unwrap();
        assert!(cleanup_stale(&root_link).is_err());
        cleanup_stale(&root).unwrap();
        assert!(!nested.exists());
        assert!(!stale.exists());
        assert!(wrong.is_dir());
        assert_eq!(fs::read(regular).unwrap(), b"keep");
        assert!(fs::symlink_metadata(link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(outside.join("key")).unwrap(), b"keep");
    }

    #[test]
    fn issues_with_expected_arguments_and_scrubbed_environment() {
        let (tmp, issuer) = setup(concat!(
            "[ \"$1\" = cert ] && [ \"$2\" = --cert-file ] && ",
            "[ \"$4\" = --key-file ] && [ \"$6\" = nova.example.ts.net ] || exit 7\n",
            "[ -z \"$SECRET_SHOULD_NOT_EXIST\" ] || exit 8\n",
            "printf 'certificate\\n' > \"$3\"; printf 'key\\n' > \"$5\""));
        assert_eq!(issuer.issue("nova.example.ts.net").unwrap(), b"certificate\nkey\n");
        assert_clean(&tmp);
    }

    #[test]
    fn errors_are_categorized_and_scratch_is_removed() {
        for (script, expected) in [
            ("exit 1", IssueError::Failed(Some(1))),
            ("echo access denied >&2; exit 1", IssueError::NotPermitted),
            ("printf key > \"$5\"", IssueError::BadOutput),
            ("printf cert > \"$3\"; head -c 70000 /dev/zero > \"$5\"", IssueError::BadOutput),
            ("yes X | head -c 10000", IssueError::BadOutput),
            ("sleep 30 & wait", IssueError::TimedOut),
        ] {
            let (tmp, mut issuer) = setup(script);
            if expected == IssueError::TimedOut { issuer.timeout = Duration::from_millis(150); }
            assert_eq!(issuer.issue("nova.example.ts.net").unwrap_err(), expected, "{script}");
            assert_clean(&tmp);
        }
    }

    #[tokio::test]
    async fn shutdown_cancels_running_issuer_and_removes_scratch() {
        use crate::daemon::pwa::{run_with_issuer, PwaCertStore, PwaConfig};
        use tokio::{net::TcpListener, sync::watch};
        let (tmp, issuer) = setup(concat!(
            "root=${3%/*}; root=${root%/*}\n",
            "sleep 30 & echo $! > \"$root/pid\"; wait"));
        let store = PwaCertStore::new(tmp.path().join("cert"), "nova.example.ts.net").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let (stop, rx) = watch::channel(false);
        let task = tokio::spawn(run_with_issuer(PwaConfig::for_tests(addr, "nova.example.ts.net"),
            store, Arc::new(|| 0), Duration::from_millis(10), rx, Some(Arc::new(issuer))));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !tmp.path().join("pid").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        stop.send(true).unwrap();
        tokio::time::timeout_at(deadline, task).await.unwrap().unwrap();
        let pid: u32 = fs::read_to_string(tmp.path().join("pid")).unwrap().trim().parse().unwrap();
        tokio::time::timeout_at(deadline, async {
            loop {
                let state = fs::read_to_string(format!("/proc/{pid}/stat"));
                if state.as_ref().map_or(true, |s| s.rsplit_once(") ")
                    .is_some_and(|(_, tail)| tail.starts_with('Z'))) { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("child still running");
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 3, "scratch directory remains");
    }

    #[test]
    fn timeout_kills_children_and_cleans_scratch() {
        let (tmp, mut issuer) = setup(concat!(
            "root=${3%/*}; root=${root%/*}\n",
            "sleep 30 & echo $! > \"$root/pid\"; wait"));
        issuer.timeout = Duration::from_millis(150);
        assert_eq!(issuer.issue("nova.example.ts.net").unwrap_err(), IssueError::TimedOut);
        let pid: u32 = fs::read_to_string(tmp.path().join("pid")).unwrap().trim().parse().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let state = fs::read_to_string(format!("/proc/{pid}/stat"));
            if state.as_ref().map_or(true, |s| s.rsplit_once(") ")
                .is_some_and(|(_, tail)| tail.starts_with('Z'))) { break; }
            assert!(Instant::now() < deadline, "child still running");
            std::thread::sleep(Duration::from_millis(10));
        }
        let entries = fs::read_dir(tmp.path()).unwrap().count();
        assert_eq!(entries, 2, "scratch directory remains");
    }
}
